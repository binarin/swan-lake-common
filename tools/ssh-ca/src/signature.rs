//! Re-encoding of ECDSA CA signatures whose integers carry redundant leading
//! zero bytes.
//!
//! trezor-agent returns ECDSA signatures with r and s always one byte longer
//! than the field, zero-padded. OpenSSH strips such zeros when it reads an
//! mpint, so `ssh-keygen` and `sshd` accept the certificate; ssh-key refuses
//! it. The integers keep their values and the signed part of the certificate
//! is copied unchanged, so the re-encoded certificate carries the same
//! signature over the same bytes.

use anyhow::{Result, bail};
use ssh_encoding::base64::{Base64, Encoding};
use ssh_encoding::{Decode, Encode, Reader};
use ssh_key::Algorithm;
use ssh_key::public::KeyData;

const ECDSA_SIGNATURE_ALGORITHMS: [&str; 3] = [
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
];

/// The certificate in OpenSSH text form with the redundant leading zero bytes
/// of its ECDSA CA signature integers removed. `None` when the CA signature is
/// not ECDSA, has no such bytes, or the certificate cannot be walked: there is
/// nothing to re-encode. Errors refuse an ECDSA signature that is malformed
/// beyond that padding.
pub fn reencode_ecdsa_signature(text: &str) -> Result<Option<String>> {
    let mut fields = text.trim().splitn(3, ' ');
    let (Some(kind), Some(data)) = (fields.next(), fields.next()) else {
        return Ok(None);
    };
    let comment = fields.next();
    let Ok(blob) = Base64::decode_vec(data) else {
        return Ok(None);
    };
    let Some(signature_at) = signature_offset(&blob) else {
        return Ok(None);
    };

    let mut rest = &blob[signature_at..];
    let Ok(signature) = Vec::<u8>::decode(&mut rest) else {
        return Ok(None);
    };
    let mut sig = signature.as_slice();
    let Ok(algorithm) = String::decode(&mut sig) else {
        return Ok(None);
    };
    if !ECDSA_SIGNATURE_ALGORITHMS.contains(&algorithm.as_str()) {
        return Ok(None);
    }
    if !rest.is_empty() {
        bail!("unexpected data after the CA signature");
    }
    let (Ok(integers), true) = (Vec::<u8>::decode(&mut sig), sig.is_empty()) else {
        bail!("malformed {algorithm} CA signature");
    };
    let mut ints = integers.as_slice();
    let (Ok(r), Ok(s), true) = (
        Vec::<u8>::decode(&mut ints),
        Vec::<u8>::decode(&mut ints),
        ints.is_empty(),
    ) else {
        bail!("malformed {algorithm} CA signature");
    };
    let (r_min, s_min) = (minimal_mpint(&r)?, minimal_mpint(&s)?);
    if r_min.len() == r.len() && s_min.len() == s.len() {
        return Ok(None);
    }

    let mut canonical_integers = Vec::new();
    let mut canonical_signature = Vec::new();
    let mut canonical = blob[..signature_at].to_vec();
    r_min.encode(&mut canonical_integers)?;
    s_min.encode(&mut canonical_integers)?;
    algorithm.encode(&mut canonical_signature)?;
    canonical_integers.encode(&mut canonical_signature)?;
    canonical_signature.encode(&mut canonical)?;

    let mut out = format!("{kind} {}", Base64::encode_string(&canonical));
    if let Some(comment) = comment {
        out.push(' ');
        out.push_str(comment);
    }
    Ok(Some(out))
}

/// Offset of the signature, the last field of a certificate blob; everything
/// before it is the signed part.
fn signature_offset(blob: &[u8]) -> Option<usize> {
    certificate_offsets(blob).map(|o| o.signature)
}

/// Byte offsets of fields in a certificate blob.
pub struct CertificateOffsets {
    /// The 8-byte `valid before` timestamp.
    pub valid_before: usize,
    /// The signature, the last field; everything before it is signed.
    pub signature: usize,
}

/// `None` when the blob is not a certificate that can be walked.
pub fn certificate_offsets(blob: &[u8]) -> Option<CertificateOffsets> {
    let mut r = blob;
    let algorithm = Algorithm::new_certificate(&String::decode(&mut r).ok()?).ok()?;
    r.drain_prefixed().ok()?; // nonce
    // The subject key fields follow without the key's algorithm name, which
    // KeyData::decode expects first.
    let mut key = Vec::new();
    algorithm.as_str().encode(&mut key).ok()?;
    let name_len = key.len();
    key.extend_from_slice(r);
    let mut key_reader = key.as_slice();
    KeyData::decode(&mut key_reader).ok()?;
    r = &r[key.len() - key_reader.len() - name_len..];
    r.drain(8 + 4).ok()?; // serial, type
    r.drain_prefixed().ok()?; // key id
    r.drain_prefixed().ok()?; // principals
    r.drain(8).ok()?; // valid after
    let valid_before = blob.len() - r.len();
    r.drain(8).ok()?;
    r.drain_prefixed().ok()?; // critical options
    r.drain_prefixed().ok()?; // extensions
    r.drain_prefixed().ok()?; // reserved
    r.drain_prefixed().ok()?; // signature key
    Some(CertificateOffsets {
        valid_before,
        signature: blob.len() - r.len(),
    })
}

/// The mpint without leading zero bytes that do not keep it positive.
fn minimal_mpint(mpint: &[u8]) -> Result<&[u8]> {
    if mpint.first().is_some_and(|b| b & 0x80 != 0) {
        bail!("the CA signature has a negative ECDSA integer");
    }
    let mut m = mpint;
    while let [0, rest @ ..] = m
        && rest.first().is_none_or(|b| b & 0x80 == 0)
    {
        m = rest;
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ssh_key::{Certificate, Mpint, PublicKey};

    /// Signed by a Trezor through trezor-agent; both integers are padded.
    const TREZOR_CERT: &str = "ssh-ed25519-cert-v01@openssh.com AAAAIHNzaC1lZDI1NTE5LWNlcnQtdjAxQG9wZW5zc2guY29tAAAAIFuJg7zYLbrDGJYTL41phP5D9+VMjKW6cxt/mJTqmmkzAAAAIPjFI1yt00/TlNkut8zs3sLtl9a2aqIYr/rQ1lr5KjFRAAAAAAAAAAAAAAABAAAAC3RyZXpvci10ZXN0AAAACAAAAAR0ZXN0AAAAAGsOlTwAAAAAaw6WxAAAAAAAAACCAAAAFXBlcm1pdC1YMTEtZm9yd2FyZGluZwAAAAAAAAAXcGVybWl0LWFnZW50LWZvcndhcmRpbmcAAAAAAAAAFnBlcm1pdC1wb3J0LWZvcndhcmRpbmcAAAAAAAAACnBlcm1pdC1wdHkAAAAAAAAADnBlcm1pdC11c2VyLXJjAAAAAAAAAAAAAABoAAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBKx4e7PnTrPabkbTwYVsCum+j/Fxgs46NR2ltvgqmUnsJyxVm42rhoqNBp9+1D2Xt0WxikWUBXpe5liSPZzFleoAAABlAAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAABKAAAAIQAW3u4RQl1h1vLX1GFY7XSYU+h/1HQWuOLSRiLQB6KsbwAAACEAfw/Fu2c6tYYZGVDgklRvbaBIv/bO6SuE9ZcaTrg0pEk= binarin@furfur";

    /// hsm-tz-ca, from modules/ssh-trust/_registry.nix.
    const HSM_TZ_CA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBKx4e7PnTrPabkbTwYVsCum+j/Fxgs46NR2ltvgqmUnsJyxVm42rhoqNBp9+1D2Xt0WxikWUBXpe5liSPZzFleo=";

    fn blob(text: &str) -> Vec<u8> {
        Base64::decode_vec(text.split(' ').nth(1).unwrap()).unwrap()
    }

    /// (signed part, r, s) of a certificate blob.
    fn split(blob: &[u8]) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let at = signature_offset(blob).unwrap();
        let mut sig = &blob[at..];
        let sig = Vec::<u8>::decode(&mut sig).unwrap();
        let mut sig = sig.as_slice();
        String::decode(&mut sig).unwrap();
        let ints = Vec::<u8>::decode(&mut sig).unwrap();
        let mut ints = ints.as_slice();
        let r = Vec::<u8>::decode(&mut ints).unwrap();
        let s = Vec::<u8>::decode(&mut ints).unwrap();
        (blob[..at].to_vec(), r, s)
    }

    fn with_text(text: &str, edit: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut b = blob(text);
        edit(&mut b);
        format!(
            "ssh-ed25519-cert-v01@openssh.com {}",
            Base64::encode_string(&b)
        )
    }

    #[test]
    fn trezor_certificate_is_reencoded_and_verifies() {
        assert!(Certificate::from_openssh(TREZOR_CERT).is_err());

        let canonical = reencode_ecdsa_signature(TREZOR_CERT).unwrap().unwrap();
        let cert = Certificate::from_openssh(&canonical).unwrap();
        assert_eq!(cert.comment(), "binarin@furfur");
        assert_eq!(cert.key_id(), "trezor-test");
        let ca = PublicKey::from_openssh(HSM_TZ_CA).unwrap();
        assert_eq!(cert.signature_key(), ca.key_data());
        cert.verify_signature().unwrap();

        let (tbs, r, s) = split(&blob(TREZOR_CERT));
        let (canonical_tbs, canonical_r, canonical_s) = split(&blob(&canonical));
        assert_eq!(canonical_tbs, tbs);
        assert_eq!((r[0], s[0]), (0, 0));
        assert_eq!(canonical_r, r[1..]);
        assert_eq!(canonical_s, s[1..]);
        assert!(Mpint::from_bytes(&canonical_r).is_ok());
        assert!(Mpint::from_bytes(&canonical_s).is_ok());

        // Already canonical: nothing to do.
        assert_eq!(reencode_ecdsa_signature(&canonical).unwrap(), None);
    }

    #[test]
    fn corrupted_padded_signature_is_reencoded_but_does_not_verify() {
        let (tbs, r, mut s) = split(&blob(TREZOR_CERT));
        *s.last_mut().unwrap() ^= 1;
        let text = with_text(TREZOR_CERT, |b| {
            *b = tbs.clone();
            let mut ints = Vec::new();
            r.encode(&mut ints).unwrap();
            s.encode(&mut ints).unwrap();
            let mut sig = Vec::new();
            "ecdsa-sha2-nistp256".encode(&mut sig).unwrap();
            ints.encode(&mut sig).unwrap();
            sig.encode(b).unwrap();
        });
        let canonical = reencode_ecdsa_signature(&text).unwrap().unwrap();
        let cert = Certificate::from_openssh(&canonical).unwrap();
        assert!(cert.verify_signature().is_err());
    }

    #[test]
    fn negative_integer_is_refused() {
        let (tbs, r, s) = split(&blob(TREZOR_CERT));
        // r without its zero byte has the high bit clear; force it negative.
        let mut negative = r[1..].to_vec();
        negative[0] |= 0x80;
        let text = with_text(TREZOR_CERT, |b| {
            *b = tbs.clone();
            let mut ints = Vec::new();
            negative.encode(&mut ints).unwrap();
            s.encode(&mut ints).unwrap();
            let mut sig = Vec::new();
            "ecdsa-sha2-nistp256".encode(&mut sig).unwrap();
            ints.encode(&mut sig).unwrap();
            sig.encode(b).unwrap();
        });
        let err = reencode_ecdsa_signature(&text).unwrap_err();
        assert!(err.to_string().contains("negative"), "{err}");
    }

    #[test]
    fn trailing_data_is_refused() {
        let text = with_text(TREZOR_CERT, |b| b.push(0));
        let err = reencode_ecdsa_signature(&text).unwrap_err();
        assert!(err.to_string().contains("after the CA signature"), "{err}");

        // Extra bytes after the integers, inside the signature.
        let (tbs, r, s) = split(&blob(TREZOR_CERT));
        let text = with_text(TREZOR_CERT, |b| {
            *b = tbs.clone();
            let mut ints = Vec::new();
            r.encode(&mut ints).unwrap();
            s.encode(&mut ints).unwrap();
            ints.push(0);
            let mut sig = Vec::new();
            "ecdsa-sha2-nistp256".encode(&mut sig).unwrap();
            ints.encode(&mut sig).unwrap();
            sig.encode(b).unwrap();
        });
        let err = reencode_ecdsa_signature(&text).unwrap_err();
        assert!(err.to_string().contains("malformed"), "{err}");
    }

    #[test]
    fn mpint_minimal_form() {
        assert_eq!(minimal_mpint(&[0, 0x7f, 1]).unwrap(), &[0x7f, 1]);
        assert_eq!(minimal_mpint(&[0, 0, 0x7f]).unwrap(), &[0x7f]);
        assert_eq!(minimal_mpint(&[0, 0x80]).unwrap(), &[0, 0x80]);
        assert_eq!(minimal_mpint(&[0, 0, 0x80]).unwrap(), &[0, 0x80]);
        assert_eq!(minimal_mpint(&[0x7f]).unwrap(), &[0x7f]);
        assert!(minimal_mpint(&[0x80]).is_err());
    }
}
