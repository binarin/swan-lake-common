use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env,
    ffi::{CString, OsStr, OsString},
    fs,
    io::{BufRead, BufReader, ErrorKind, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, symlink},
        process::CommandExt,
    },
    path::{Component, Path, PathBuf},
    process::{Child, Command, ExitCode, Output, Stdio},
    sync::atomic::{AtomicI32, Ordering},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, anyhow, bail};
use clap::{Parser, Subcommand};
use serde_json::Value;

#[derive(Parser)]
#[command(
    name = "secretctl",
    version,
    about = "Recipient-policy driven sops encryption for a secrets tree",
    after_help = EXIT_STATUS_HELP
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Encrypt plaintext files and re-key sops files whose recipients differ from the policy
    #[command(after_help = ENCRYPT_HELP)]
    Encrypt {
        #[arg(long, help = "Print the planned actions; never run sops")]
        dry_run: bool,
        #[arg(
            short,
            long,
            help = "List every file, including those already matching the policy"
        )]
        verbose: bool,
        #[arg(
            long,
            value_name = "PATH",
            help = "Secrets root directory [default: <git toplevel>/secrets]"
        )]
        root: Option<PathBuf>,
        directory: Option<PathBuf>,
    },
    /// Manage machines in the secrets tree
    Machine {
        #[command(subcommand)]
        command: MachineCommands,
    },
}

#[derive(Subcommand)]
enum MachineCommands {
    /// Generate a machine's age identity and ed25519 SSH host key into the secrets tree
    #[command(after_help = MACHINE_ADD_HELP)]
    Add {
        #[arg(
            long,
            value_name = "PATH",
            help = "Secrets root directory inside a Git worktree [default: <git toplevel>/secrets]"
        )]
        root: Option<PathBuf>,
        /// Machine name, matching [a-zA-Z0-9][a-zA-Z0-9_-]* like `provision`
        name: String,
    },
}

const EXIT_STATUS_HELP: &str = "Exit status: 0 = nothing pending (or all actions applied), \
                                1 = --dry-run found pending actions, 2 = error.";
const ENCRYPT_HELP: &str = "\
Output: each file that needs an action (encrypt, or rotate with the recipients
to add (+) and remove (-)) followed by its policy recipients, one per line,
then a count of the files already matching the policy (`N other file(s) ok`,
or `N file(s) ok` when none needs an action; no line when there are none).
--verbose lists every file, `ok` ones included, instead of that count. On a
terminal the actions are coloured, unless NO_COLOR is set and not empty.

PGP recipients: sops encrypts for them with the public keys in the GPG keyring
of `gpg` from PATH (or SOPS_GPG_EXEC) and GNUPGHOME. Before running sops,
secretctl looks up each PGP recipient of the pending actions there. A key that
is missing there or cannot encrypt (expired, revoked, no encryption subkey) is
offered for import from the committed key <FINGERPRINT>.asc in
$SECRETCTL_PGP_KEYS (the Nix package sets it to swan-lake-common's keys/pgp),
after checking its fingerprint, that it has a usable encryption key, no
secret key material and nothing besides the key (such as a revocation
certificate); the import needs a yes on the terminal (stdin).
Declined, without a terminal or without a committed key, secretctl stops
before running sops. --dry-run never runs gpg; it fails when
a PGP recipient of the discovered files has no committed key (only a warning
while SECRETCTL_PGP_KEYS is unset).

Exit status: 0 = nothing pending (or all actions applied), \
1 = --dry-run found pending actions, 2 = error.";
const MACHINE_ADD_HELP: &str = "\
Creates exactly these files below the secrets root:
  keys/machines/<name>.age-key                         public age recipient
  keys/machines/<name>.ssh_host_ed25519-key.public     public SSH host key
  values/machines/<name>/<name>.age-key                marker symlink to the recipient
  values/machines/<name>/openssh/ssh_host_ed25519_key  sops binary SSH host key
  values/roots/<name>.private                          sops binary age identity

Keys are generated in a private /dev/shm directory (tmpfs required, core dumps
disabled); only ciphertext and public files reach the tree, each written
atomically. Recipients come only from the marker policy, as for
`encrypt`. Refuses if any of the files already exists. The new files are
recorded with `git add --intent-to-add`; no content is staged or committed.
If a step fails or the run is interrupted (SIGINT, SIGTERM, SIGHUP), the files,
directories and index entries this run created are removed again.

PGP recipients need their public key in the GPG keyring, as for `encrypt`
(see `secretctl encrypt --help`); a missing or unusable one is offered for
import before any key is generated.

Exit status: 0 = machine added, 2 = error.";
/// Exit status of `encrypt --dry-run` when at least one file needs an action.
const EXIT_PENDING: u8 = 1;
/// Exit status for every error, matching clap's usage-error status.
const EXIT_ERROR: u8 = 2;

/// SOPS_* variables passed through to sops. They only select decryption
/// identities (age keys, ssh keys, the gpg binary) or the order in which they
/// are tried. Every other SOPS_* variable is removed because it could add
/// recipients (SOPS_AGE_RECIPIENTS, SOPS_PGP_FP, SOPS_KMS_ARN, ...), load a
/// different config (SOPS_CONFIG) or route key operations to a remote key
/// service (SOPS_KEYSERVICE). Non-SOPS variables such as GNUPGHOME, HOME,
/// XDG_CONFIG_HOME (default age key file), GPG_AGENT_INFO and PATH (gpg, age
/// plugins) are kept as they are.
const SOPS_ENV_KEPT: [&str; 7] = [
    "SOPS_AGE_KEY",
    "SOPS_AGE_KEY_FILE",
    "SOPS_AGE_KEY_CMD",
    "SOPS_AGE_SSH_PRIVATE_KEY_FILE",
    "SOPS_AGE_SSH_PRIVATE_KEY_CMD",
    "SOPS_GPG_EXEC",
    "SOPS_DECRYPTION_ORDER",
];
/// Master-key kinds that the recipient policy cannot express; a sops file using
/// any of them is rejected rather than silently re-keyed. Together with `age`
/// and `pgp` these are all master-key fields of the sops 3.13 metadata block.
/// SSH keys have no field of their own: sops stores them as age recipients
/// (`ssh-ed25519 ...`) under `age`, where they show up as policy drift.
const UNSUPPORTED_MASTER_KEYS: [&str; 6] = [
    "kms",
    "gcp_kms",
    "azure_kv",
    "hc_vault",
    "hckms",
    "key_groups",
];

fn error(path: &Path, reason: impl std::fmt::Display) -> anyhow::Error {
    anyhow!("{}: {reason}", path.display())
}
fn metadata(path: &Path) -> Result<fs::Metadata> {
    fs::symlink_metadata(path).map_err(|e| error(path, e))
}
fn boundary(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path.join(".git")) {
        Ok(_) => Err(error(path, "nested Git repository/worktree boundary")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(error(path, e)),
    }
}

enum ResolutionStep {
    Component(OsString),
    EndLink(PathBuf),
}

fn resolve(root: &Path, relative: &Path, links: bool) -> Result<PathBuf> {
    let mut pending: VecDeque<ResolutionStep> = relative
        .components()
        .map(|c| ResolutionStep::Component(c.as_os_str().to_owned()))
        .collect();
    let mut current = root.to_owned();
    let mut active_links = BTreeSet::new();
    while let Some(step) = pending.pop_front() {
        let part = match step {
            ResolutionStep::Component(part) => part,
            ResolutionStep::EndLink(path) => {
                active_links.remove(&path);
                continue;
            }
        };
        if part == "." {
            continue;
        }
        if part == ".." {
            if current == root {
                return Err(error(&current, "path escapes secrets root"));
            }
            current.pop();
            continue;
        }
        if Path::new(&part)
            .components()
            .any(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
        {
            return Err(error(&current, "absolute link/path is forbidden"));
        }
        current.push(&part);
        let meta = metadata(&current)?;
        if meta.file_type().is_symlink() {
            if !links {
                return Err(error(&current, "unexpected content symlink"));
            }
            if !active_links.insert(current.clone()) {
                return Err(error(&current, "cyclic marker link chain"));
            }
            let target = fs::read_link(&current).map_err(|e| error(&current, e))?;
            if target.is_absolute() {
                return Err(error(&current, "absolute marker link is forbidden"));
            }
            pending.push_front(ResolutionStep::EndLink(current.clone()));
            current.pop();
            for c in target.components().rev() {
                pending.push_front(ResolutionStep::Component(c.as_os_str().to_owned()));
            }
        } else if meta.is_dir() {
            boundary(&current)?;
        } else if pending
            .iter()
            .any(|s| matches!(s, ResolutionStep::Component(_)))
        {
            return Err(error(&current, "non-directory path component"));
        }
    }
    Ok(current)
}

fn age(value: &str) -> Result<()> {
    if value.bytes().any(|b| b.is_ascii_uppercase()) {
        bail!("age recipient must be lowercase");
    }
    let (hrp, data) = value
        .rsplit_once('1')
        .ok_or_else(|| anyhow!("missing Bech32 separator"))?;
    if hrp == "age1pq" {
        bail!("hybrid age recipients are unsupported");
    }
    if hrp != "age" {
        let name = hrp
            .strip_prefix("age1")
            .ok_or_else(|| anyhow!("invalid age HRP"))?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+._-".contains(&b))
        {
            bail!("invalid age plugin name");
        }
    }
    let alphabet = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let words: Vec<u8> = data
        .bytes()
        .map(|b| {
            alphabet
                .iter()
                .position(|&x| x == b)
                .map(|n| n as u8)
                .ok_or_else(|| anyhow!("invalid Bech32 character"))
        })
        .collect::<std::result::Result<_, _>>()?;
    if words.len() < 6 {
        bail!("missing Bech32 checksum");
    }
    let mut chk = 1u32;
    for v in hrp
        .bytes()
        .map(|b| b >> 5)
        .chain(std::iter::once(0))
        .chain(hrp.bytes().map(|b| b & 31))
        .chain(words.iter().copied())
    {
        let top = chk >> 25;
        chk = ((chk & 0x1ffffff) << 5) ^ u32::from(v);
        for (i, g) in [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3]
            .iter()
            .enumerate()
        {
            if (top >> i) & 1 != 0 {
                chk ^= g;
            }
        }
    }
    if chk != 1 {
        bail!("invalid Bech32 checksum");
    }
    let payload = &words[..words.len() - 6];
    let bits = payload.len() * 5;
    let remainder = bits % 8;
    if remainder >= 5 || (remainder > 0 && payload.last().unwrap() & ((1 << remainder) - 1) != 0) {
        bail!("invalid Bech32 padding");
    }
    if hrp == "age" && bits / 8 != 32 {
        bail!("native age recipient must encode 32 bytes");
    }
    Ok(())
}

fn recipient(path: &Path, pgp: bool) -> Result<String> {
    let file = fs::File::open(path).map_err(|e| error(path, e))?;
    let mut bytes = Vec::new();
    BufReader::new(file)
        .read_until(b'\n', &mut bytes)
        .map_err(|e| error(path, e))?;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let value = std::str::from_utf8(&bytes)
        .map_err(|_| error(path, "non-ASCII recipient"))?
        .trim_matches([' ', '\t']);
    if value.is_empty()
        || !value.is_ascii()
        || value.bytes().any(|b| b.is_ascii_whitespace() || b == 0)
    {
        return Err(error(path, "empty or malformed recipient"));
    }
    if pgp {
        if ![40, 64].contains(&value.len()) || !value.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(error(path, "expected full 40- or 64-digit PGP fingerprint"));
        }
        Ok(format!("pgp:{}", value.to_ascii_uppercase()))
    } else {
        age(value).map_err(|e| error(path, e))?;
        Ok(format!("age:{value}"))
    }
}
fn marker(path: &Path) -> Option<bool> {
    let name = path.file_name()?.as_encoded_bytes();
    if name.ends_with(b".pgp-key") {
        Some(true)
    } else if name.ends_with(b".age-key") {
        Some(false)
    } else {
        None
    }
}
fn entries(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = fs::read_dir(dir)
        .map_err(|e| error(dir, e))?
        .map(|e| e.map(|e| e.path()).map_err(|e| error(dir, e)))
        .collect::<Result<Vec<_>>>()?;
    paths.sort();
    Ok(paths)
}
fn policy(root: &Path, dir: &Path, inherited: &BTreeSet<String>) -> Result<BTreeSet<String>> {
    let mut recipients = inherited.clone();
    for path in entries(dir)? {
        if let Some(pgp) = marker(&path) {
            let meta = metadata(&path)?;
            if meta.file_type().is_symlink() {
                let target = resolve(root, path.strip_prefix(root).unwrap(), true)
                    .map_err(|e| error(&path, e))?;
                if !metadata(&target)?.is_file() {
                    return Err(error(&path, "marker target is not a regular file"));
                }
                recipients.insert(recipient(&target, pgp)?);
            }
        }
    }
    Ok(recipients)
}
fn walk(
    root: &Path,
    dir: &Path,
    inherited: &BTreeSet<String>,
    output: &mut Vec<(PathBuf, BTreeSet<String>)>,
) -> Result<()> {
    let recipients = policy(root, dir, inherited)?;
    for path in entries(dir)? {
        let meta = metadata(&path)?;
        if meta.file_type().is_symlink() {
            if marker(&path).is_some() {
                continue;
            }
            return Err(error(&path, "unexpected content symlink"));
        }
        if meta.is_dir() {
            boundary(&path)?;
            walk(root, &path, &recipients, output)?;
        } else if meta.is_file() {
            if marker(&path).is_some() && path.starts_with(root.join("values")) {
                eprintln!(
                    "secretctl: warning: {}: regular file with a marker name is ignored \
                     as a recipient; a marker must be a symlink to the key file",
                    path.display()
                );
            }
            if marker(&path).is_some()
                || path
                    .file_name()
                    .unwrap()
                    .as_encoded_bytes()
                    .ends_with(b".public")
            {
                continue;
            }
            if recipients.is_empty() {
                return Err(error(&path, "empty effective recipient set"));
            }
            output.push((path, recipients.clone()));
        } else {
            return Err(error(&path, "unsupported filesystem entry"));
        }
    }
    Ok(())
}

/// Entries of `dir`, or none if it does not exist; it must be a real directory.
fn entries_if_dir(dir: &Path) -> Result<Vec<PathBuf>> {
    match fs::symlink_metadata(dir) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(error(dir, e)),
        Ok(meta) if meta.is_dir() => entries(dir),
        Ok(_) => Err(error(dir, "expected a real directory")),
    }
}
/// A machine is `keys/machines/<m>.age-key` plus its marker
/// `values/machines/<m>/<m>.age-key` (as `machine add` creates them); either
/// half without the other is an error.
fn check_machines(root: &Path) -> Result<()> {
    let keys = root.join("keys/machines");
    let values = root.join("values/machines");
    for path in entries_if_dir(&keys)? {
        let file_name = path.file_name().unwrap();
        let Some(machine) = file_name.as_bytes().strip_suffix(b".age-key") else {
            continue;
        };
        let marker = values.join(OsStr::from_bytes(machine)).join(file_name);
        match fs::symlink_metadata(&marker) {
            Ok(meta) if meta.file_type().is_symlink() => {}
            Ok(_) => return Err(error(&marker, "machine marker is not a symlink")),
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Err(error(
                    &path,
                    format!("machine recipient without marker {}", marker.display()),
                ));
            }
            Err(e) => return Err(error(&marker, e)),
        }
    }
    for path in entries_if_dir(&values)? {
        if !metadata(&path)?.is_dir() {
            continue;
        }
        let mut file_name = path.file_name().unwrap().to_owned();
        file_name.push(".age-key");
        let recipient = keys.join(file_name);
        match fs::symlink_metadata(&recipient) {
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Err(error(
                    &path,
                    format!("machine directory without {}", recipient.display()),
                ));
            }
            Err(e) => return Err(error(&recipient, e)),
        }
    }
    Ok(())
}

/// Recipients currently listed in a sops file: normalised policy form
/// (`age:<recipient>`, `pgp:<UPPERHEX>`) mapped to the value as stored, which
/// is what `sops rotate --rm-*` must be given.
type Recipients = BTreeMap<String, String>;

#[derive(PartialEq)]
enum Action {
    Encrypt,
    Rotate {
        add: Vec<String>,
        remove: Vec<(String, String)>,
    },
    UpToDate,
}
impl Action {
    fn describe(&self, colour: Colour) -> String {
        match self {
            Action::Encrypt => colour.paint(Colour::YELLOW, "encrypt"),
            Action::UpToDate => colour.paint(Colour::GREEN, "ok"),
            Action::Rotate { add, remove } => {
                std::iter::once(colour.paint(Colour::YELLOW, "rotate"))
                    .chain(
                        add.iter()
                            .map(|r| colour.paint(Colour::GREEN, &format!("+{r}"))),
                    )
                    .chain(
                        remove
                            .iter()
                            .map(|(r, _)| colour.paint(Colour::RED, &format!("-{r}"))),
                    )
                    .collect::<Vec<_>>()
                    .join(" ")
            }
        }
    }
}

/// Whether `encrypt` colours its listing with ANSI escapes.
#[derive(Clone, Copy)]
struct Colour(bool);
impl Colour {
    const OFF: Colour = Colour(false);
    const RED: &str = "31";
    const GREEN: &str = "32";
    const YELLOW: &str = "33";
    /// On when stdout is a terminal and NO_COLOR is unset or empty.
    fn for_stdout() -> Colour {
        let no_color = env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        Colour(!no_color && std::io::IsTerminal::is_terminal(&std::io::stdout()))
    }
    fn paint(self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

struct Candidate {
    path: PathBuf,
    policy: BTreeSet<String>,
    action: Action,
}

fn malformed(path: &Path, reason: impl std::fmt::Display) -> anyhow::Error {
    error(path, format!("malformed sops file: {reason}"))
}
fn stored_recipients(
    path: &Path,
    sops: &serde_json::Map<String, Value>,
    kind: &str,
    field: &str,
) -> Result<Vec<String>> {
    match sops.get(kind) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(entries)) => entries
            .iter()
            .map(|entry| match entry.get(field).and_then(Value::as_str) {
                Some(value) if !value.is_empty() && !value.contains(',') => Ok(value.to_owned()),
                _ => Err(malformed(
                    path,
                    format!("`sops.{kind}` entry without a valid `{field}`"),
                )),
            })
            .collect(),
        Some(_) => Err(malformed(path, format!("`sops.{kind}` is not a list"))),
    }
}
/// Classifies a candidate: `None` means plaintext, otherwise the file is a
/// sops binary-format file (`{"data": ..., "sops": {...}}`) with these
/// recipients. A JSON object with a top-level `sops` key that does not fit is
/// an error, never plaintext. Contents never appear in messages.
fn sops_recipients(path: &Path) -> Result<Option<Recipients>> {
    let bytes = fs::read(path).map_err(|e| error(path, e))?;
    let Ok(Value::Object(document)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(None);
    };
    let Some(sops) = document.get("sops") else {
        return Ok(None);
    };
    let Value::Object(sops) = sops else {
        return Err(malformed(path, "`sops` is not an object"));
    };
    if !sops.get("mac").is_some_and(Value::is_string) {
        return Err(malformed(path, "missing string `sops.mac`"));
    }
    for kind in UNSUPPORTED_MASTER_KEYS {
        match sops.get(kind) {
            None | Some(Value::Null) => {}
            Some(Value::Array(entries)) if entries.is_empty() => {}
            Some(_) => {
                return Err(malformed(
                    path,
                    format!("unsupported master key type `sops.{kind}`"),
                ));
            }
        }
    }
    if document.len() != 2 || !document.get("data").is_some_and(Value::is_string) {
        return Err(malformed(
            path,
            "not sops binary format (expected only a string `data` and `sops`)",
        ));
    }
    let mut recipients = Recipients::new();
    for recipient in stored_recipients(path, sops, "age", "recipient")? {
        recipients.insert(format!("age:{recipient}"), recipient);
    }
    for fingerprint in stored_recipients(path, sops, "pgp", "fp")? {
        recipients.insert(
            format!("pgp:{}", fingerprint.to_ascii_uppercase()),
            fingerprint,
        );
    }
    if recipients.is_empty() {
        return Err(malformed(path, "no age or pgp recipients"));
    }
    Ok(Some(recipients))
}
fn plan(path: &Path, policy: &BTreeSet<String>) -> Result<Action> {
    let Some(current) = sops_recipients(path)? else {
        return Ok(Action::Encrypt);
    };
    let add: Vec<String> = policy
        .iter()
        .filter(|r| !current.contains_key(*r))
        .cloned()
        .collect();
    let remove: Vec<(String, String)> = current
        .into_iter()
        .filter(|(r, _)| !policy.contains(r))
        .collect();
    Ok(if add.is_empty() && remove.is_empty() {
        Action::UpToDate
    } else {
        Action::Rotate { add, remove }
    })
}

fn push_list<'a>(args: &mut Vec<String>, flag: &str, values: impl Iterator<Item = &'a str>) {
    let values: Vec<&str> = values.collect();
    if !values.is_empty() {
        args.push(flag.to_owned());
        args.push(values.join(","));
    }
}
/// Values of normalised recipients of one kind, without the `age:`/`pgp:` prefix.
fn of_kind<'a>(
    recipients: impl IntoIterator<Item = &'a String>,
    kind: &'static str,
) -> impl Iterator<Item = &'a str> {
    recipients
        .into_iter()
        .filter_map(move |r| r.strip_prefix(kind))
}
/// `sops --config /dev/null` with the SOPS_* environment reduced to
/// `SOPS_ENV_KEPT`. `--config /dev/null` stops sops from searching for a
/// `.sops.yaml` whose creation rules or store settings could change recipients
/// or output format; keys always come from the flags.
fn sops() -> Command {
    let mut command = Command::new("sops");
    for (key, _) in env::vars_os() {
        let bytes = key.as_encoded_bytes();
        if bytes.starts_with(b"SOPS_") && !SOPS_ENV_KEPT.iter().any(|k| k.as_bytes() == bytes) {
            command.env_remove(&key);
        }
    }
    command.args(["--config", "/dev/null"]);
    command
}
/// `--age`/`--pgp` arguments of `sops encrypt` for exactly `policy`.
fn encrypt_recipient_args(args: &mut Vec<String>, policy: &BTreeSet<String>) {
    push_list(args, "--age", of_kind(policy, "age:"));
    push_list(args, "--pgp", of_kind(policy, "pgp:"));
}
const SOPS_BINARY_ARGS: [&str; 4] = ["--input-type", "binary", "--output-type", "binary"];
/// The sops invocation for an action.
fn sops_command(candidate: &Candidate) -> Option<Command> {
    let mut args = Vec::new();
    match &candidate.action {
        Action::UpToDate => return None,
        Action::Encrypt => {
            args.extend(["encrypt", "-i"].map(str::to_owned));
            encrypt_recipient_args(&mut args, &candidate.policy);
        }
        Action::Rotate { add, remove } => {
            args.extend(["rotate", "-i"].map(str::to_owned));
            push_list(&mut args, "--add-age", of_kind(add, "age:"));
            push_list(&mut args, "--add-pgp", of_kind(add, "pgp:"));
            let stored = |kind: &'static str| {
                remove
                    .iter()
                    .filter(move |(r, _)| r.starts_with(kind))
                    .map(|(_, stored)| stored.as_str())
            };
            push_list(&mut args, "--rm-age", stored("age:"));
            push_list(&mut args, "--rm-pgp", stored("pgp:"));
        }
    }
    args.extend(SOPS_BINARY_ARGS.map(str::to_owned));
    let mut command = sops();
    // Candidate paths are absolute, so they cannot be mistaken for options.
    command.args(args).arg(&candidate.path);
    Some(command)
}

/// Directory of committed armored PGP public keys, one `<FINGERPRINT>.asc`
/// per key; the Nix package sets it to swan-lake-common's `keys/pgp`.
const PGP_KEYS_ENV: &str = "SECRETCTL_PGP_KEYS";
fn pgp_keys_dir() -> Option<PathBuf> {
    env::var_os(PGP_KEYS_ENV)
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
}
/// Fingerprints (upper-case hex) of the PGP recipients among `recipients`.
fn pgp_fingerprints<'a>(recipients: impl IntoIterator<Item = &'a String>) -> BTreeSet<&'a str> {
    of_kind(recipients, "pgp:").collect()
}
/// The `--dry-run` part of the PGP key check; never runs gpg. Every PGP
/// recipient needs a committed public key, so that encrypting for it works
/// on any host. Without `SECRETCTL_PGP_KEYS` this is only a warning.
fn check_committed_pgp_keys(fingerprints: &BTreeSet<&str>) -> Result<()> {
    if fingerprints.is_empty() {
        return Ok(());
    }
    let Some(dir) = pgp_keys_dir() else {
        eprintln!(
            "secretctl: warning: {PGP_KEYS_ENV} is not set; not checking that PGP recipients \
             have a committed public key"
        );
        return Ok(());
    };
    let missing: Vec<String> = fingerprints
        .iter()
        .filter(|fingerprint| !dir.join(format!("{fingerprint}.asc")).is_file())
        .map(|fingerprint| format!("pgp:{fingerprint}"))
        .collect();
    if !missing.is_empty() {
        bail!(
            "PGP recipient(s) without a committed public key <FINGERPRINT>.asc in {}:\n  {}",
            dir.display(),
            missing.join("\n  ")
        );
    }
    Ok(())
}

/// A key from `gpg --with-colons` output.
#[derive(Default)]
struct PgpKey {
    /// Primary key fingerprint, upper-case hex.
    fingerprint: String,
    /// User IDs as gpg prints them (C-style escapes).
    uids: Vec<String>,
    /// gpg's usable capabilities of the whole key include encryption, and the
    /// primary key is not expired, revoked or invalid.
    can_encrypt: bool,
    /// The listing has secret (sub)key records.
    secret: bool,
}
fn parse_gpg_colons(stdout: &[u8]) -> Vec<PgpKey> {
    let mut keys: Vec<PgpKey> = Vec::new();
    // The next `fpr` record belongs to the primary key just started.
    let mut primary_fpr_pending = false;
    for line in String::from_utf8_lossy(stdout).lines() {
        let fields: Vec<&str> = line.split(':').collect();
        let field = |n: usize| fields.get(n).copied().unwrap_or("");
        match field(0) {
            kind @ ("pub" | "sec") => {
                keys.push(PgpKey {
                    can_encrypt: field(11).contains('E') && !matches!(field(1), "e" | "r" | "i"),
                    secret: kind == "sec",
                    ..PgpKey::default()
                });
                primary_fpr_pending = true;
            }
            "fpr" if primary_fpr_pending => {
                if let Some(key) = keys.last_mut() {
                    key.fingerprint = field(9).to_ascii_uppercase();
                }
                primary_fpr_pending = false;
            }
            "sub" | "ssb" => {
                primary_fpr_pending = false;
                if let Some(key) = keys.last_mut() {
                    key.secret |= field(0) == "ssb";
                }
            }
            "uid" => {
                if let Some(key) = keys.last_mut() {
                    key.uids.push(field(9).to_owned());
                }
            }
            _ => {}
        }
    }
    keys
}
/// The `gpg` that sops runs (`SOPS_GPG_EXEC`, else `gpg` from PATH), so that
/// secretctl looks at the keyring sops will use. GNUPGHOME is inherited.
fn gpg() -> Command {
    let mut gpg = Command::new(env::var_os("SOPS_GPG_EXEC").unwrap_or_else(|| "gpg".into()));
    gpg.args(["--batch", "--with-colons"]).stdin(Stdio::null());
    gpg
}
fn gpg_output(command: &mut Command, what: &str) -> Result<Output> {
    command
        .output()
        .map_err(|e| anyhow!("cannot run gpg ({what}): {e}"))
}
/// Like `gpg_output`, with `input` as gpg's stdin.
fn gpg_output_with_input(command: &mut Command, input: &[u8], what: &str) -> Result<Output> {
    use std::io::Write;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("cannot run gpg ({what}): {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let (written, output) = thread::scope(|scope| {
        let writer = scope.spawn(move || stdin.write_all(input));
        let output = child.wait_with_output();
        (writer.join().expect("stdin writer panicked"), output)
    });
    let output = output.map_err(|e| anyhow!("cannot run gpg ({what}): {e}"))?;
    // A gpg that failed may have stopped reading; its status and stderr say
    // why. One that succeeded must have read all of `input`.
    if let Err(e) = written
        && output.status.success()
    {
        bail!("cannot write to gpg ({what}): {e}");
    }
    Ok(output)
}
/// Whether the caller's keyring has a public key with primary fingerprint
/// `fingerprint` that can encrypt. A copy that cannot (expired, revoked, no
/// encryption subkey) counts as missing, so that the committed key, which
/// may be newer, is offered. gpg's exit status does not tell a missing key
/// from a missing keyring, so only the listing counts.
fn gpg_has_usable_public_key(fingerprint: &str) -> Result<bool> {
    let output = gpg_output(
        gpg().args(["--list-keys", "--", fingerprint]),
        "--list-keys",
    )?;
    Ok(parse_gpg_colons(&output.stdout)
        .iter()
        .any(|key| !key.secret && key.fingerprint == fingerprint && key.can_encrypt))
}
/// Reads `armored`, the content of the committed key `path`, with
/// `gpg --show-keys` (nothing is imported) and checks that it is exactly the
/// public key of `fingerprint` and can encrypt, then that its packets are
/// that key alone.
fn verify_committed_pgp_key(path: &Path, armored: &[u8], fingerprint: &str) -> Result<PgpKey> {
    let output = gpg_output_with_input(gpg().arg("--show-keys"), armored, "--show-keys")?;
    if !output.status.success() {
        return Err(error(
            path,
            format!(
                "gpg --show-keys failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    let mut keys = parse_gpg_colons(&output.stdout);
    if keys.len() != 1 {
        return Err(error(
            path,
            format!("expected exactly one PGP key, found {}", keys.len()),
        ));
    }
    let key = keys.pop().unwrap();
    if key.secret {
        return Err(error(path, "contains secret key material"));
    }
    if key.fingerprint != fingerprint {
        return Err(error(
            path,
            format!(
                "primary key fingerprint {} does not match recipient pgp:{fingerprint}",
                key.fingerprint
            ),
        ));
    }
    if !key.can_encrypt {
        return Err(error(path, "has no usable encryption (sub)key"));
    }
    check_pgp_key_packets(path, armored)?;
    Ok(key)
}
/// Checks with `gpg --list-packets` (nothing is imported) that `armored`,
/// the content of the committed key `path`, is one transferable public key:
/// its public key packet first, then only its user IDs, user attributes,
/// subkeys and signatures, none of them a key revocation (class 0x20).
/// `gpg --import` applies a key revocation in the file to the key it names
/// in the keyring, whichever that is and wherever in the file it is, while
/// `--show-keys` still lists the one key as usable.
fn check_pgp_key_packets(path: &Path, armored: &[u8]) -> Result<()> {
    let output = gpg_output_with_input(gpg().arg("--list-packets"), armored, "--list-packets")?;
    if !output.status.success() {
        return Err(error(
            path,
            format!(
                "gpg --list-packets failed ({}): {}",
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }
    // Packet names (from the `:<name>:` header lines) and, for signatures,
    // the class from the `version ..., sigclass 0x..` line below.
    let mut packets: Vec<(String, Option<String>)> = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(header) = line.strip_prefix(':') {
            let name = header.split(':').next().unwrap_or("");
            packets.push((name.to_owned(), None));
        } else if let Some(fields) = line.trim_start().strip_prefix("version ")
            && let Some((name, class)) = packets.last_mut()
            && name == "signature packet"
            && class.is_none()
        {
            *class = fields
                .split(", ")
                .find_map(|field| field.strip_prefix("sigclass "))
                .map(str::to_owned);
        }
    }
    if packets.is_empty() {
        return Err(error(path, "gpg --list-packets lists no packets"));
    }
    for (n, (name, class)) in packets.iter().enumerate() {
        let problem = match (n, name.as_str(), class.as_deref()) {
            (0, "public key packet", _) => continue,
            (0, _, _) => format!("starts with a {name}, not the public key packet"),
            (_, "user ID packet" | "attribute packet" | "public sub key packet", _) => continue,
            (_, "signature packet", Some("0x20")) => {
                "contains a key revocation signature (class 0x20)".to_owned()
            }
            (_, "signature packet", Some(_)) => continue,
            (_, "signature packet", None) => {
                "contains a signature packet without a class in gpg's listing".to_owned()
            }
            (_, _, _) => format!("contains a {name} besides the key"),
        };
        return Err(error(path, problem));
    }
    Ok(())
}
/// Asks on the terminal (stdin, prompt on stderr) whether to import `key`;
/// anything but y/yes, including end of input, is a no.
fn confirm_pgp_import(path: &Path, key: &PgpKey) -> Result<bool> {
    use std::io::Write;
    let keyring = match env::var_os("GNUPGHOME") {
        Some(home) => format!("GNUPGHOME={}", Path::new(&home).display()),
        None => "the default GnuPG home".to_owned(),
    };
    let mut prompt = format!(
        "secretctl: the GPG keyring has no usable public key for PGP recipient {}\n  committed key: {}\n",
        key.fingerprint,
        path.display()
    );
    for uid in &key.uids {
        prompt.push_str(&format!("  user ID: {uid}\n"));
    }
    prompt.push_str(&format!("Import it into the keyring of {keyring}? [y/N] "));
    let mut stderr = std::io::stderr();
    stderr.write_all(prompt.as_bytes())?;
    stderr.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(
        answer.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}
/// Makes sure the caller's GPG keyring has the public key of every PGP
/// recipient sops is about to encrypt for. Usable keys are left alone; a
/// missing or unusable one is imported from its committed key once the user
/// agrees.
fn ensure_pgp_public_keys(fingerprints: &BTreeSet<&str>) -> Result<()> {
    for &fingerprint in fingerprints {
        if gpg_has_usable_public_key(fingerprint)? {
            continue;
        }
        let Some(dir) = pgp_keys_dir() else {
            bail!(
                "pgp:{fingerprint}: no usable public key in the GPG keyring, and {PGP_KEYS_ENV} \
                 is not set to the committed keys; import the key with `gpg --import`"
            );
        };
        let path = dir.join(format!("{fingerprint}.asc"));
        // Read once: gpg checks and imports these same bytes.
        let armored = match fs::read(&path) {
            Ok(armored) => armored,
            Err(e) if e.kind() == ErrorKind::NotFound => bail!(
                "pgp:{fingerprint}: no usable public key in the GPG keyring, and there is no \
                 committed key {}",
                path.display()
            ),
            Err(e) => return Err(error(&path, format!("cannot read the committed key: {e}"))),
        };
        let key = verify_committed_pgp_key(&path, &armored, fingerprint)?;
        let refused = if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
            Some("stdin is not a terminal to ask")
        } else if !confirm_pgp_import(&path, &key)? {
            Some("declined")
        } else {
            None
        };
        if let Some(reason) = refused {
            bail!(
                "pgp:{fingerprint}: no usable public key in the GPG keyring, and the committed \
                 key was not imported ({reason}); import it with `gpg --import {}` and run again",
                path.display()
            );
        }
        let output = gpg_output_with_input(gpg().arg("--import"), &armored, "--import")?;
        if !output.status.success() {
            bail!(
                "pgp:{fingerprint}: gpg --import {} failed ({}): {}",
                path.display(),
                output.status,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        if !gpg_has_usable_public_key(fingerprint)? {
            bail!(
                "pgp:{fingerprint}: imported {}, but the GPG keyring still has no usable \
                 public key for it (expired, revoked or no encryption subkey); see \
                 `gpg --list-keys {fingerprint}`",
                path.display()
            );
        }
        eprintln!("secretctl: imported pgp:{fingerprint} into the GPG keyring");
    }
    Ok(())
}

fn real_directory(root: &Path) -> Result<()> {
    let meta = metadata(root)?;
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(error(root, "secrets root must be a real directory"));
    }
    Ok(())
}
/// `git` run in `dir` with every GIT_* variable removed, so that only `dir`
/// selects the repository. Pathspecs are literal: paths are passed verbatim.
fn git(dir: &Path) -> Command {
    let mut git = Command::new("git");
    for (key, _) in env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            git.env_remove(key);
        }
    }
    git.current_dir(dir).arg("--literal-pathspecs");
    git
}
fn git_secrets_root(cwd: &Path) -> Result<PathBuf> {
    let result = git(cwd)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| anyhow!("Git discovery: {e}"))?;
    if !result.status.success() {
        return Err(error(cwd, "not inside a Git checkout/worktree"));
    }
    use std::os::unix::ffi::OsStringExt;
    let mut bytes = result.stdout;
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
    }
    let root = PathBuf::from(OsString::from_vec(bytes)).join("secrets");
    real_directory(&root)?;
    Ok(root)
}
fn secrets_root(cwd: &Path, root: Option<PathBuf>) -> Result<PathBuf> {
    let root = match root {
        Some(root) => {
            let root = cwd.join(root);
            real_directory(&root)?;
            fs::canonicalize(&root).map_err(|e| error(&root, e))?
        }
        None => git_secrets_root(cwd)?,
    };
    boundary(&root)?;
    Ok(root)
}
fn run() -> Result<u8> {
    let cwd = env::current_dir()?;
    match Cli::parse().command {
        Commands::Encrypt {
            dry_run,
            verbose,
            root,
            directory,
        } => encrypt(&cwd, dry_run, verbose, root, directory),
        Commands::Machine {
            command: MachineCommands::Add { root, name },
        } => machine_add(&cwd, root, &name),
    }
}
fn encrypt(
    cwd: &Path,
    dry_run: bool,
    verbose: bool,
    root: Option<PathBuf>,
    target: Option<PathBuf>,
) -> Result<u8> {
    let root = secrets_root(cwd, root)?;
    check_machines(&root)?;
    let requested = match target {
        Some(p) => cwd.join(p),
        None => {
            if !cwd.starts_with(root.join("values")) {
                return Err(error(
                    cwd,
                    "implicit target requires a directory inside secrets/values",
                ));
            }
            cwd.to_owned()
        }
    };
    let relative = requested
        .strip_prefix(&root)
        .map_err(|_| error(&requested, "target is outside secrets root"))?;
    let target = resolve(&root, relative, false)?;
    if !metadata(&target)?.is_dir() {
        return Err(error(&target, "target must be a directory"));
    }
    let mut inherited = BTreeSet::new();
    let mut dir = root.clone();
    for component in target.strip_prefix(&root).unwrap().components() {
        inherited = policy(&root, &dir, &inherited)?;
        dir.push(component);
    }
    let mut discovered = Vec::new();
    walk(&root, &target, &inherited, &mut discovered)?;
    discovered.sort_by(|a, b| a.0.cmp(&b.0));
    // Classify everything before printing or running sops, so that any error
    // leaves both the output and the tree untouched.
    let candidates = discovered
        .into_iter()
        .map(|(path, policy)| {
            let action = plan(&path, &policy)?;
            Ok(Candidate {
                path,
                policy,
                action,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let pending = candidates
        .iter()
        .filter(|c| !matches!(c.action, Action::UpToDate))
        .count();
    if dry_run {
        check_committed_pgp_keys(&pgp_fingerprints(candidates.iter().flat_map(|c| &c.policy)))?;
    } else {
        // `sops rotate` re-encrypts the new data key for every remaining
        // recipient, so each pending action needs all of its PGP keys.
        ensure_pgp_public_keys(&pgp_fingerprints(
            candidates
                .iter()
                .filter(|c| !matches!(c.action, Action::UpToDate))
                .flat_map(|c| &c.policy),
        ))?;
    }
    let display_base = root.parent().unwrap_or(&root);
    let colour = Colour::for_stdout();
    let mut applied = 0;
    for candidate in &candidates {
        if !verbose && matches!(candidate.action, Action::UpToDate) {
            continue;
        }
        let display = candidate.path.strip_prefix(display_base).unwrap().display();
        println!(
            "{display}: {}\n  {}",
            candidate.action.describe(colour),
            candidate
                .policy
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join("\n  ")
        );
        if dry_run {
            continue;
        }
        let Some(mut command) = sops_command(candidate) else {
            continue;
        };
        // The file may have changed since classification (e.g. it was
        // encrypted or re-keyed by another process); running the planned sops
        // command on different content could double-encrypt or mis-rotate it.
        let current = plan(&candidate.path, &candidate.policy)?;
        if current != candidate.action {
            bail!(
                "{display}: changed since classification (now: {}); stopped after \
                 {applied} of {pending} action(s), sops was not run for it",
                current.describe(Colour::OFF)
            );
        }
        std::io::Write::flush(&mut std::io::stdout())?;
        let status = command
            .status()
            .map_err(|e| error(&candidate.path, format!("cannot run sops: {e}")))?;
        if !status.success() {
            bail!(
                "{display}: sops failed ({status}); stopped after {applied} of {pending} \
                 action(s), remaining files were not touched"
            );
        }
        if !matches!(plan(&candidate.path, &candidate.policy)?, Action::UpToDate) {
            bail!(
                "{display}: sops succeeded but the result does not match the recipient \
                 policy; stopped after {applied} of {pending} action(s)"
            );
        }
        applied += 1;
    }
    let up_to_date = candidates.len() - pending;
    if !verbose && up_to_date > 0 {
        let other = if pending > 0 { "other " } else { "" };
        println!(
            "{up_to_date} {other}file(s) {}",
            colour.paint(Colour::GREEN, "ok")
        );
    }
    if dry_run && pending > 0 {
        eprintln!("secretctl: {pending} file(s) need action; run without --dry-run to apply");
        return Ok(EXIT_PENDING);
    }
    Ok(0)
}
/// Signal number caught during `machine add`, 0 if none. The handler only
/// stores it; `check_interrupt` turns it into an error between steps and after
/// every child process, so that staging cleanup and rollback run as normal code.
static CAUGHT_SIGNAL: AtomicI32 = AtomicI32::new(0);
extern "C" fn catch_signal(signal: libc::c_int) {
    CAUGHT_SIGNAL.store(signal, Ordering::SeqCst);
}
fn catch_signals() {
    let handler: extern "C" fn(libc::c_int) = catch_signal;
    for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only does an atomic store, which is
        // async-signal-safe. Children get default dispositions back on exec.
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
}
fn check_interrupt() -> Result<()> {
    match CAUGHT_SIGNAL.load(Ordering::SeqCst) {
        0 => Ok(()),
        signal => bail!("interrupted by signal {signal}"),
    }
}
/// Disables core dumps for this process and its children, like `ulimit -c 0`.
fn disable_core_dumps() -> Result<()> {
    let limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `limit` is a valid rlimit that setrlimit only reads.
    if unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limit) } != 0 {
        bail!(
            "cannot disable core dumps: {}",
            std::io::Error::last_os_error()
        );
    }
    Ok(())
}
/// Sets the process umask (inherited by children) and returns the previous one.
fn set_umask(mask: libc::mode_t) -> libc::mode_t {
    // SAFETY: umask has no preconditions and cannot fail.
    unsafe { libc::umask(mask) }
}
fn is_tmpfs(path: &Path) -> Result<bool> {
    let c_path = CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `c_path` is NUL-terminated and `stat` is writable statfs storage.
    if unsafe { libc::statfs(c_path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(error(path, std::io::Error::last_os_error()));
    }
    // SAFETY: statfs succeeded, so it initialised `stat`.
    let stat = unsafe { stat.assume_init() };
    Ok(stat.f_type == libc::TMPFS_MAGIC)
}

/// Kills the process group of `child` (started with `process_group(0)`) and
/// reaps `child`.
fn kill_group(child: &mut Child) {
    // SAFETY: kill only sends a signal. `child` is not reaped yet, so its pid,
    // which is also its process group id, cannot have been reused.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
}
type Drain = thread::JoinHandle<std::io::Result<Vec<u8>>>;
fn drain(mut pipe: impl Read + Send + 'static) -> Drain {
    thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    })
}
/// How often `run_checked` looks at `CAUGHT_SIGNAL` while a child runs.
const INTERRUPT_POLL: Duration = Duration::from_millis(20);
/// Runs `command` with stdin closed, `stdout` as given and stderr captured;
/// failure or a caught signal is an error. The child gets its own process
/// group: on a caught signal the whole group (the child and helpers it
/// started, such as gpg or age plugins) is killed and the child reaped, so
/// cleanup never waits for a blocked child.
fn run_checked(command: &mut Command, stdout: Stdio, what: &str) -> Result<Output> {
    check_interrupt()?;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .map_err(|e| anyhow!("cannot run {what}: {e}"))?;
    // Drained on threads, so that a child filling a pipe cannot block.
    let stdout = child.stdout.take().map(drain);
    let stderr = child.stderr.take().map(drain);
    let status = loop {
        if CAUGHT_SIGNAL.load(Ordering::SeqCst) != 0 {
            kill_group(&mut child);
            check_interrupt()?;
        }
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => thread::sleep(INTERRUPT_POLL),
            Err(e) => {
                kill_group(&mut child);
                bail!("cannot wait for {what}: {e}");
            }
        }
    };
    // A helper that outlived the child may still hold a pipe open.
    while ![&stdout, &stderr]
        .into_iter()
        .flatten()
        .all(|r| r.is_finished())
    {
        check_interrupt()?;
        thread::sleep(INTERRUPT_POLL);
    }
    check_interrupt()?;
    let collect = |reader: Option<Drain>| {
        reader.map_or(Ok(Vec::new()), |reader| {
            reader
                .join()
                .map_err(|_| anyhow!("{what}: output reader panicked"))?
                .map_err(|e| anyhow!("{what}: {e}"))
        })
    };
    let output = Output {
        status,
        stdout: collect(stdout)?,
        stderr: collect(stderr)?,
    };
    if !output.status.success() {
        bail!(
            "{what} failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output)
}

fn machine_name(name: &str) -> Result<()> {
    let mut bytes = name.bytes();
    let valid = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !valid {
        bail!("invalid machine name {name:?}: expected [a-zA-Z0-9][a-zA-Z0-9_-]*");
    }
    Ok(())
}

/// The files `machine add` creates, in creation order.
struct MachineFiles {
    /// `keys/machines/<m>.age-key`: the public age recipient.
    recipient: PathBuf,
    /// `keys/machines/<m>.ssh_host_ed25519-key.public`.
    ssh_public: PathBuf,
    /// `values/machines/<m>/<m>.age-key` -> `../../../keys/machines/<m>.age-key`.
    marker: PathBuf,
    /// `values/machines/<m>/openssh/ssh_host_ed25519_key`, sops binary.
    host_key: PathBuf,
    /// `values/roots/<m>.private`, sops binary `age-keygen` output.
    identity: PathBuf,
}
impl MachineFiles {
    fn new(root: &Path, name: &str) -> Self {
        Self {
            recipient: root.join(format!("keys/machines/{name}.age-key")),
            ssh_public: root.join(format!("keys/machines/{name}.ssh_host_ed25519-key.public")),
            marker: root.join(format!("values/machines/{name}/{name}.age-key")),
            host_key: root.join(format!(
                "values/machines/{name}/openssh/ssh_host_ed25519_key"
            )),
            identity: root.join(format!("values/roots/{name}.private")),
        }
    }
    fn all(&self) -> [&Path; 5] {
        [
            &self.recipient,
            &self.ssh_public,
            &self.marker,
            &self.host_key,
            &self.identity,
        ]
    }
}

/// Directories from `root` down to `dir` that do not exist yet, outermost
/// first. The existing ones must be real directories inside the worktree.
fn missing_dirs(root: &Path, dir: &Path) -> Result<Vec<PathBuf>> {
    let mut current = root.to_owned();
    let mut missing = Vec::new();
    for component in dir.strip_prefix(root).unwrap().components() {
        current.push(component);
        if !missing.is_empty() {
            missing.push(current.clone());
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => boundary(&current)?,
            Ok(_) => return Err(error(&current, "expected a real directory")),
            Err(e) if e.kind() == ErrorKind::NotFound => missing.push(current.clone()),
            Err(e) => return Err(error(&current, e)),
        }
    }
    Ok(missing)
}
/// The recipients `encrypt` would give a file directly in `dir`: the markers
/// of `root` and of every directory down to `dir`. Directories that do not
/// exist yet contribute nothing.
fn effective_policy(root: &Path, dir: &Path) -> Result<BTreeSet<String>> {
    let missing = missing_dirs(root, dir)?;
    let mut recipients = policy(root, root, &BTreeSet::new())?;
    let mut current = root.to_owned();
    for component in dir.strip_prefix(root).unwrap().components() {
        current.push(component);
        if missing.contains(&current) {
            break;
        }
        recipients = policy(root, &current, &recipients)?;
    }
    Ok(recipients)
}

/// A private directory in memory-backed /dev/shm for generated private keys,
/// staged the way `provision` stages a decrypted identity. Removed on drop.
struct Staging(PathBuf);
impl Staging {
    fn new() -> Result<Self> {
        let shm = Path::new("/dev/shm");
        if !is_tmpfs(shm)? {
            bail!("/dev/shm must be memory-backed tmpfs");
        }
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        for attempt in 0..100 {
            let dir = shm.join(format!(
                "secretctl-machine-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            match fs::DirBuilder::new().mode(0o700).create(&dir) {
                Ok(()) => return Ok(Self(dir)),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(error(&dir, e)),
            }
        }
        bail!("cannot create a staging directory in /dev/shm");
    }
}
impl Drop for Staging {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            eprintln!("secretctl: warning: {}: {e}", self.0.display());
        }
    }
}

/// Freshly generated keys: public parts in memory, private parts staged.
struct MachineKeys {
    /// `age1...` recipient of `identity`.
    recipient: String,
    /// Full `age-keygen` output.
    identity: PathBuf,
    ssh_public: Vec<u8>,
    host_key: PathBuf,
}
fn generate_keys(staging: &Staging, name: &str) -> Result<MachineKeys> {
    let identity = staging.0.join("age-identity");
    let host_key = staging.0.join("ssh_host_ed25519_key");
    let previous = set_umask(0o077);
    let generated = (|| {
        // age 1.4 makes hybrid post-quantum keys by default, and `age()`
        // refuses their recipients.
        run_checked(
            Command::new("age-keygen")
                .arg("-pq=false")
                .arg("-o")
                .arg(&identity),
            Stdio::piped(),
            "age-keygen",
        )?;
        let output = run_checked(
            Command::new("age-keygen").arg("-y").arg(&identity),
            Stdio::piped(),
            "age-keygen -y",
        )?;
        run_checked(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C"])
                .arg(format!("root@{name}"))
                .arg("-f")
                .arg(&host_key),
            Stdio::piped(),
            "ssh-keygen",
        )?;
        Ok::<_, anyhow::Error>(output.stdout)
    })();
    set_umask(previous);
    let recipient = String::from_utf8(generated?)
        .map_err(|_| anyhow!("age-keygen -y printed a non-UTF-8 recipient"))?
        .trim()
        .to_owned();
    age(&recipient).map_err(|e| anyhow!("age-keygen -y: {e}"))?;
    let ssh_public = host_key.with_extension("pub");
    let ssh_public = fs::read(&ssh_public).map_err(|e| error(&ssh_public, e))?;
    Ok(MachineKeys {
        recipient,
        identity,
        ssh_public,
        host_key,
    })
}

/// Everything one `machine add` run created, so that a failure removes
/// exactly that and nothing that existed before.
#[derive(Default)]
struct Created {
    dirs: Vec<PathBuf>,
    /// Includes temporary files that are not renamed into place yet.
    files: Vec<PathBuf>,
    /// Index entries for `MachineFiles` may exist (from `git add`).
    indexed: bool,
}
impl Created {
    /// Undoes the run; returns the problems it could not undo.
    fn rollback(&self, root: &Path, files: &MachineFiles) -> Vec<String> {
        let mut problems = Vec::new();
        if self.indexed {
            let result = git(root)
                .args(["rm", "--cached", "--quiet", "--ignore-unmatch", "--"])
                .args(files.all())
                .output();
            match result {
                Ok(o) if o.status.success() => {}
                Ok(o) => problems.push(format!(
                    "git rm --cached failed: {}",
                    String::from_utf8_lossy(&o.stderr).trim()
                )),
                Err(e) => problems.push(format!("cannot run git rm --cached: {e}")),
            }
        }
        for path in self.files.iter().rev() {
            match fs::remove_file(path) {
                Err(e) if e.kind() != ErrorKind::NotFound => {
                    problems.push(format!("{}: {e}", path.display()))
                }
                _ => {}
            }
        }
        for dir in self.dirs.iter().rev() {
            if let Err(e) = fs::remove_dir(dir) {
                problems.push(format!("{}: {e}", dir.display()));
            }
        }
        problems
    }
}

/// Writes `path` atomically: `fill` writes a temporary file next to it, which
/// is then renamed into place.
fn write_new(
    path: &Path,
    created: &mut Created,
    fill: impl FnOnce(&Path, &mut fs::File) -> Result<()>,
) -> Result<()> {
    let mut temporary = OsString::from(".");
    temporary.push(path.file_name().unwrap());
    temporary.push(format!(".secretctl-{}.tmp", std::process::id()));
    let temporary = path.with_file_name(temporary);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(|e| error(&temporary, e))?;
    created.files.push(temporary.clone());
    fill(&temporary, &mut file)?;
    file.sync_all().map_err(|e| error(&temporary, e))?;
    fs::rename(&temporary, path).map_err(|e| error(path, e))?;
    *created.files.last_mut().unwrap() = path.to_owned();
    check_interrupt()
}
/// Encrypts the staged `plaintext` for exactly `policy` into `path`; the
/// result is checked with the same classification `encrypt` uses.
fn write_encrypted(
    plaintext: &Path,
    policy: &BTreeSet<String>,
    path: &Path,
    created: &mut Created,
) -> Result<()> {
    if policy.is_empty() {
        return Err(error(path, "empty effective recipient set"));
    }
    write_new(path, created, |temporary, file| {
        let mut args = vec!["encrypt".to_owned()];
        encrypt_recipient_args(&mut args, policy);
        args.extend(SOPS_BINARY_ARGS.map(str::to_owned));
        let stdout = file.try_clone().map_err(|e| error(temporary, e))?;
        // The staged path is absolute, so it cannot be mistaken for an option.
        run_checked(
            sops().args(args).arg(plaintext),
            stdout.into(),
            &format!("sops for {}", path.display()),
        )?;
        if plan(temporary, policy)? != Action::UpToDate {
            return Err(error(
                path,
                "sops succeeded but the result does not match the recipient policy",
            ));
        }
        Ok(())
    })
}
fn write_machine(
    root: &Path,
    files: &MachineFiles,
    keys: &MachineKeys,
    name: &str,
    created: &mut Created,
) -> Result<()> {
    for file in files.all() {
        for dir in missing_dirs(root, file.parent().unwrap())? {
            fs::create_dir(&dir).map_err(|e| error(&dir, e))?;
            created.dirs.push(dir);
        }
    }
    write_new(&files.recipient, created, |temporary, file| {
        std::io::Write::write_all(file, format!("{}\n", keys.recipient).as_bytes())
            .map_err(|e| error(temporary, e))
    })?;
    write_new(&files.ssh_public, created, |temporary, file| {
        std::io::Write::write_all(file, &keys.ssh_public).map_err(|e| error(temporary, e))
    })?;
    // A symlink cannot be filled in place: replace the empty temporary file.
    write_new(&files.marker, created, |temporary, _| {
        fs::remove_file(temporary).map_err(|e| error(temporary, e))?;
        symlink(format!("../../../keys/machines/{name}.age-key"), temporary)
            .map_err(|e| error(temporary, e))
    })?;
    // The host key policy now includes the machine through its new marker.
    let host_key_policy = effective_policy(root, files.host_key.parent().unwrap())?;
    if !host_key_policy.contains(&format!("age:{}", keys.recipient)) {
        return Err(error(&files.marker, "new machine marker is not effective"));
    }
    write_encrypted(&keys.host_key, &host_key_policy, &files.host_key, created)?;
    let identity_policy = effective_policy(root, files.identity.parent().unwrap())?;
    write_encrypted(&keys.identity, &identity_policy, &files.identity, created)?;
    created.indexed = true;
    run_checked(
        git(root)
            .args(["add", "--intent-to-add", "--"])
            .args(files.all()),
        Stdio::piped(),
        "git add --intent-to-add",
    )?;
    Ok(())
}
fn machine_add(cwd: &Path, root: Option<PathBuf>, name: &str) -> Result<u8> {
    machine_name(name)?;
    let root = secrets_root(cwd, root)?;
    let toplevel = git(&root)
        .args(["rev-parse", "--show-toplevel"])
        .output()
        .map_err(|e| anyhow!("Git discovery: {e}"))?;
    if !toplevel.status.success() {
        return Err(error(&root, "secrets root is not inside a Git worktree"));
    }
    let display_base = root.parent().unwrap_or(&root).to_owned();
    let shown = |path: &Path| {
        path.strip_prefix(&display_base)
            .unwrap()
            .display()
            .to_string()
    };
    let files = MachineFiles::new(&root, name);
    for file in files.all() {
        missing_dirs(&root, file.parent().unwrap())?;
    }
    // An index entry without a file is also an existing artefact; rollback
    // must only ever drop index entries this run added.
    let indexed = run_checked(
        git(&root)
            .args(["ls-files", "--cached", "-z", "--"])
            .args(files.all()),
        Stdio::piped(),
        "git ls-files",
    )?;
    let indexed: BTreeSet<PathBuf> = indexed
        .stdout
        .split(|&b| b == 0)
        .filter(|entry| !entry.is_empty())
        .map(|entry| root.join(OsStr::from_bytes(entry)))
        .collect();
    let mut existing = Vec::new();
    for path in files.all() {
        match fs::symlink_metadata(path) {
            Ok(_) => existing.push(shown(path)),
            Err(e) if e.kind() == ErrorKind::NotFound => {
                if indexed.contains(path) {
                    existing.push(format!("{} (only in the Git index)", shown(path)));
                }
            }
            Err(e) => return Err(error(path, e)),
        }
    }
    if !existing.is_empty() {
        bail!(
            "machine {name} already exists; refusing to touch:\n  {}",
            existing.join("\n  ")
        );
    }
    let identity_policy = effective_policy(&root, files.identity.parent().unwrap())?;
    if identity_policy.is_empty() {
        return Err(error(
            files.identity.parent().unwrap(),
            "empty effective recipient set",
        ));
    }
    // Before the signal handlers: the import prompt must stay interruptible.
    // The new machine marker only adds an age recipient.
    let host_key_policy = effective_policy(&root, files.host_key.parent().unwrap())?;
    ensure_pgp_public_keys(&pgp_fingerprints(
        identity_policy.iter().chain(&host_key_policy),
    ))?;
    catch_signals();
    disable_core_dumps()?;
    let staging = Staging::new()?;
    let mut created = Created::default();
    let result = generate_keys(&staging, name)
        .and_then(|keys| write_machine(&root, &files, &keys, name, &mut created));
    drop(staging);
    if let Err(e) = result {
        let problems = created.rollback(&root, &files);
        if problems.is_empty() {
            bail!("{e}\nmachine {name} not added; this run's changes were undone");
        }
        bail!(
            "{e}\nmachine {name} not added; could not undo:\n  {}",
            problems.join("\n  ")
        );
    }
    println!("added machine {name}:");
    for path in files.all() {
        println!("  {}", shown(path));
    }
    println!(
        "The new files are recorded with `git add --intent-to-add`; review, stage and commit them.\n\
         Next steps:\n  \
         1. write machines/{name}.nix\n  \
         2. provision {name} --target-host USER@HOST --dry-run"
    );
    Ok(0)
}

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("secretctl: {e}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describe_colours_only_when_colour_is_on() {
        let rotate = Action::Rotate {
            add: vec!["age:new".to_owned()],
            remove: vec![("age:old".to_owned(), "old".to_owned())],
        };
        assert_eq!(rotate.describe(Colour::OFF), "rotate +age:new -age:old");
        assert_eq!(
            rotate.describe(Colour(true)),
            "\x1b[33mrotate\x1b[0m \x1b[32m+age:new\x1b[0m \x1b[31m-age:old\x1b[0m"
        );
        assert_eq!(Action::UpToDate.describe(Colour(true)), "\x1b[32mok\x1b[0m");
        assert_eq!(
            Action::Encrypt.describe(Colour(true)),
            "\x1b[33mencrypt\x1b[0m"
        );
    }
}
