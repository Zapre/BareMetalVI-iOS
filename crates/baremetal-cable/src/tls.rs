//! TLS with the phone, from the pairing.
//!
//! When somebody tapped "Trust", this computer and the phone agreed on certificates: one for each side, both
//! signed by a root made for the occasion. No authority of the internet has anything to do with it, so the usual
//! check of a certificate (who signed it, for which name, until when) says nothing here. What counts is that the
//! phone shows the very certificate of the pairing and can sign with its key. That is asked for byte by byte.
//!
//! The certificates come in a form that the usual check does not even read (version 1, nothing in them but a
//! key), so the key is taken out by the few lines at the end.

use std::sync::Arc;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::{ResolvesClientCert, Resumption};
use rustls::crypto::{self, CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::sign::CertifiedKey;
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, Error, PeerMisbehaved, SignatureScheme,
};

use crate::notes::note;

/// Who does the arithmetic: the small one of the two that rustls brings.
#[expect(
    deprecated,
    reason = "it lacks what helps against tomorrow's computers; no phone on a cable knows that"
)]
pub(crate) fn provider() -> Arc<CryptoProvider> {
    Arc::new(crypto::ring::default_provider())
}

/// How this computer talks with one phone. All three are what a pairing holds: PEM, or the bare certificate.
pub(crate) fn config(
    phone: &[u8],
    computer: &[u8],
    computer_key: &[u8],
) -> Result<Arc<ClientConfig>, String> {
    let provider = provider();
    let phone = certificate(phone).ok_or("the phone's certificate cannot be read")?;
    let key = OwnedKey::of(&phone).ok_or("no key in the phone's certificate")?;
    let only = OnlyThisPhone {
        key,
        phone,
        known: provider.signature_verification_algorithms,
    };
    let computer = computer_with(computer, computer_key, &provider)?;
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(only))
        .with_client_cert_resolver(Arc::new(ThisComputer(computer)));
    // There is no name to send, and every line is a session of its own.
    config.enable_sni = false;
    config.resumption = Resumption::disabled();
    Ok(Arc::new(config))
}

pub(crate) fn certificate(text: &[u8]) -> Option<CertificateDer<'static>> {
    match text.starts_with(&[0x30]) {
        true => Some(text.to_vec().into()),
        false => CertificateDer::from_pem_slice(text).ok(),
    }
}

/// A certificate with its key, for whichever side shows it.
pub(crate) fn computer_with(
    cert: &[u8],
    key: &[u8],
    provider: &CryptoProvider,
) -> Result<Arc<CertifiedKey>, String> {
    let cert = certificate(cert).ok_or("the computer's certificate cannot be read")?;
    let key = PrivateKeyDer::from_pem_slice(key).map_err(|e| format!("the key: {e}"))?;
    let key = provider.key_provider.load_private_key(key);
    let key = key.map_err(|e| format!("the key: {e}"))?;
    Ok(Arc::new(CertifiedKey::new(vec![cert], key)))
}

#[derive(Debug)]
struct ThisComputer(Arc<CertifiedKey>);

impl ResolvesClientCert for ThisComputer {
    fn resolve(&self, _: &[&[u8]], _: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

/// Takes the one certificate of the pairing, nothing else.
#[derive(Debug)]
struct OnlyThisPhone {
    phone: CertificateDer<'static>,
    key: OwnedKey,
    known: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for OnlyThisPhone {
    fn verify_server_cert(
        &self,
        shown: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if *shown == self.phone {
            return Ok(ServerCertVerified::assertion());
        }
        // Tells apart a phone that wraps its key anew from another phone.
        let same = OwnedKey::of(shown).is_some_and(|key| key == self.key);
        note(format!(
            "the phone shows another certificate than the pairing's, {}",
            if same {
                "with the same key"
            } else {
                "with another key"
            }
        ));
        Err(CertificateError::ApplicationVerificationFailure.into())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        _: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.key
            .signed(&self.known, message, signed.scheme, signed.signature())
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        _: &CertificateDer<'_>,
        signed: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.key
            .signed_13(&self.known, message, signed.scheme, signed.signature())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.known.supported_schemes()
    }
}

/// The public key in a certificate: how it is used, and its bits.
struct Key<'a> {
    kind: &'a [u8],
    bits: &'a [u8],
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OwnedKey {
    kind: Vec<u8>,
    bits: Vec<u8>,
}

impl<'a> Key<'a> {
    fn of(certificate: &'a [u8]) -> Option<Key<'a>> {
        const SEQUENCE: u8 = 0x30;
        const BITS: u8 = 0x03;
        const VERSION: u8 = 0xa0;
        let (whole, _) = field(certificate, SEQUENCE)?;
        let (mut rest, _) = field(whole, SEQUENCE)?;
        if let Some((_, after)) = field(rest, VERSION) {
            rest = after;
        }
        // Number, way of signing, who signed, how long, for whom.
        for kind in [0x02, SEQUENCE, SEQUENCE, SEQUENCE, SEQUENCE] {
            rest = field(rest, kind)?.1;
        }
        let (key, _) = field(rest, SEQUENCE)?;
        let (kind, after) = field(key, SEQUENCE)?;
        let (bits, _) = field(after, BITS)?;
        // The first byte says how many bits of the last one do not count.
        let (&0, bits) = bits.split_first()? else {
            return None;
        };
        Some(Key { kind, bits })
    }
}

impl OwnedKey {
    pub fn of(certificate: &[u8]) -> Option<OwnedKey> {
        let key = Key::of(certificate)?;
        Some(OwnedKey {
            kind: key.kind.to_vec(),
            bits: key.bits.to_vec(),
        })
    }

    /// Whether whoever has the other half of this key signed the message.
    pub fn signed(
        &self,
        known: &WebPkiSupportedAlgorithms,
        message: &[u8],
        scheme: SignatureScheme,
        signature: &[u8],
    ) -> Result<HandshakeSignatureValid, Error> {
        let ways = known.mapping.iter().filter(|(s, _)| *s == scheme);
        let right = ways.flat_map(|(_, ways)| ways.iter()).any(|way| {
            way.public_key_alg_id().as_ref() == self.kind
                && way.verify_signature(&self.bits, message, signature).is_ok()
        });
        match right {
            true => Ok(HandshakeSignatureValid::assertion()),
            false => Err(CertificateError::BadSignature.into()),
        }
    }

    /// The same for TLS 1.3, which knows no signatures of the old kind.
    pub fn signed_13(
        &self,
        known: &WebPkiSupportedAlgorithms,
        message: &[u8],
        scheme: SignatureScheme,
        signature: &[u8],
    ) -> Result<HandshakeSignatureValid, Error> {
        use SignatureScheme as S;
        let old = [
            S::RSA_PKCS1_SHA1,
            S::RSA_PKCS1_SHA256,
            S::RSA_PKCS1_SHA384,
            S::RSA_PKCS1_SHA512,
        ];
        if old.contains(&scheme) {
            return Err(PeerMisbehaved::SignedHandshakeWithUnadvertisedSigScheme.into());
        }
        self.signed(known, message, scheme, signature)
    }
}

/// The field at the beginning of `input` if it is of this kind, and what follows it.
fn field(input: &[u8], kind: u8) -> Option<(&[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first, mut rest) = rest.split_first()?;
    if tag != kind {
        return None;
    }
    let mut length = usize::from(first);
    if first & 0x80 != 0 {
        // Then it says how many bytes the length has. Four are more than any certificate needs.
        let (bytes, after) = rest.split_at_checked(usize::from(first & 0x7f))?;
        if bytes.is_empty() || bytes.len() > 4 {
            return None;
        }
        length = bytes.iter().fold(0, |n, b| n << 8 | usize::from(*b));
        rest = after;
    }
    rest.split_at_checked(length)
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::ServerName;

    use super::*;
    use crate::made_up::keys::{PHONE, PHONE_KEY, PHONE_OLD, STRANGER, STRANGER_KEY};

    fn der(pem: &str) -> CertificateDer<'static> {
        certificate(pem.as_bytes()).unwrap()
    }

    fn only(phone: &str) -> OnlyThisPhone {
        OnlyThisPhone {
            key: OwnedKey::of(&der(phone)).unwrap(),
            phone: der(phone),
            known: provider().signature_verification_algorithms,
        }
    }

    fn taken(shown: &[u8]) -> bool {
        let name = ServerName::try_from("127.0.0.1").unwrap();
        let shown = CertificateDer::from(shown);
        let end = only(PHONE).verify_server_cert(&shown, &[], &name, &[], UnixTime::now());
        end.is_ok()
    }

    /// Signs with a key as the other side does it.
    fn sign(key: &str, message: &[u8], scheme: SignatureScheme) -> Vec<u8> {
        let key = PrivateKeyDer::from_pem_slice(key.as_bytes()).unwrap();
        let key = provider().key_provider.load_private_key(key).unwrap();
        let signer = key.choose_scheme(&[scheme]).unwrap();
        signer.sign(message).unwrap()
    }

    #[test]
    fn the_key_is_found_in_certificates_of_both_forms() {
        let key = OwnedKey::of(&der(PHONE)).unwrap();
        assert_eq!(OwnedKey::of(&der(PHONE_OLD)), Some(key.clone()));
        assert_ne!(OwnedKey::of(&der(STRANGER)), Some(key));
    }

    #[test]
    fn a_damaged_certificate_does_no_harm() {
        for whole in [der(PHONE), der(PHONE_OLD)] {
            let key = OwnedKey::of(&whole);
            for cut in 0..whole.len() {
                assert_eq!(OwnedKey::of(&whole[..cut]), None, "cut at {cut}");
            }
            for at in 0..whole.len() {
                let mut other = whole.to_vec();
                other[at] ^= 0xff;
                // Whatever it says, it says it.
                let _ = OwnedKey::of(&other);
            }
            assert!(key.is_some());
        }
    }

    #[test]
    fn nothing_but_the_certificate_of_the_pairing_is_taken() {
        assert!(taken(&der(PHONE)));
        assert!(!taken(&der(STRANGER)));
        // The same key in another certificate is another certificate.
        assert!(!taken(&der(PHONE_OLD)));
        assert!(!taken(&[]));
        for at in [4, 100, 400, der(PHONE).len() - 1] {
            let mut other = der(PHONE).to_vec();
            other[at] ^= 1;
            assert!(!taken(&other), "another byte at {at}");
        }
    }

    /// Showing the certificate is not enough: it is no secret.
    #[test]
    fn who_shows_the_certificate_has_to_have_its_key() {
        use SignatureScheme as S;
        let (phone, message) = (only(PHONE), b"what both sides have said so far");
        for scheme in [S::RSA_PSS_SHA256, S::RSA_PSS_SHA512, S::RSA_PKCS1_SHA256] {
            let right = sign(PHONE_KEY, message, scheme);
            let another = sign(STRANGER_KEY, message, scheme);
            let old = scheme == S::RSA_PKCS1_SHA256;
            let known = &phone.known;
            for (newest, words, signature, good) in [
                (false, &message[..], &right, true),
                (false, b"something else", &right, false),
                (false, message, &another, false),
                // TLS 1.3 has done away with the old way of signing.
                (true, message, &right, !old),
                (true, b"something else", &right, false),
                (true, message, &another, false),
            ] {
                let end = match newest {
                    true => phone.key.signed_13(known, words, scheme, signature),
                    false => phone.key.signed(known, words, scheme, signature),
                };
                assert_eq!(end.is_ok(), good, "{scheme:?}, 1.3: {newest}");
            }
        }
    }

    #[test]
    fn a_pairing_that_cannot_be_read_is_an_error() {
        use crate::made_up::keys::{COMPUTER, COMPUTER_KEY};
        let of = |phone: &str, computer: &str, key: &str| {
            config(phone.as_bytes(), computer.as_bytes(), key.as_bytes()).is_ok()
        };
        assert!(of(PHONE, COMPUTER, COMPUTER_KEY));
        assert!(of(PHONE_OLD, COMPUTER, COMPUTER_KEY));
        assert!(!of("", COMPUTER, COMPUTER_KEY));
        assert!(!of("0", COMPUTER, COMPUTER_KEY));
        assert!(!of(PHONE, "", COMPUTER_KEY));
        assert!(!of(PHONE, COMPUTER, ""));
        assert!(!of(PHONE, COMPUTER, COMPUTER));
    }
}
