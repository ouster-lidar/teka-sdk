use crate::tpk::{Certificate, ComponentType, SigningKey};
use anyhow::{ensure, Context, Result};
use cms::{
    cert::{CertificateChoices, IssuerAndSerialNumber},
    content_info::{CmsVersion, ContentInfo},
    revocation::RevocationInfoChoices,
    signed_data::{
        DigestAlgorithmIdentifiers, EncapsulatedContentInfo, SignerIdentifier, SignerInfo,
        SignerInfos,
    },
};
use der::{
    asn1::{Any, ObjectIdentifier, OctetString},
    Decode, Encode, Tag, Tagged,
};
use ring::{digest, rand::SystemRandom, signature};
use spki::AlgorithmIdentifierOwned;

const ID_SIGNED_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.2");
const ID_DATA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.7.1");
const ID_SHA256: ObjectIdentifier = ObjectIdentifier::new_unwrap("2.16.840.1.101.3.4.2.1");
const ID_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const RSA_BYTES: usize = 3072 / 8;

// OpenSSL's PKCS#7 writer preserves certificate order in the implicit set.
#[derive(der::Sequence)]
pub(super) struct SignedData {
    version: CmsVersion,
    digest_algorithms: DigestAlgorithmIdentifiers,
    encap_content_info: EncapsulatedContentInfo,
    #[asn1(context_specific = "0", tag_mode = "IMPLICIT", optional = "true")]
    certificates: Option<Vec<CertificateChoices>>,
    #[asn1(context_specific = "1", tag_mode = "IMPLICIT", optional = "true")]
    crls: Option<RevocationInfoChoices>,
    pub(super) signer_infos: SignerInfos,
}

pub(super) fn signed_data(info: ContentInfo) -> Result<SignedData> {
    ensure!(info.content_type == ID_SIGNED_DATA, "CMS is not SignedData");
    Ok(info.content.decode_as()?)
}

fn parse(der: &[u8]) -> Result<SignedData> {
    let info = ContentInfo::from_der(der).context("parse CMS signature")?;
    let signed = signed_data(info)?;
    let canonical = ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&signed)?,
    };
    ensure!(canonical.to_der()? == der, "CMS is not canonical DER");
    Ok(signed)
}

fn manifest_size(content: &[u8]) -> Result<()> {
    ensure!(
        !content.is_empty() && content.len() as u64 <= crate::tpk::MAX_MANIFEST,
        "CMS manifest exceeds limit or is empty"
    );
    Ok(())
}

fn content(signed: &SignedData) -> Result<Option<&[u8]>> {
    ensure!(
        signed.encap_content_info.econtent_type == ID_DATA,
        "CMS content is not binary data"
    );
    signed
        .encap_content_info
        .econtent
        .as_ref()
        .map(|bytes| {
            ensure!(bytes.tag() == Tag::OctetString, "invalid CMS content");
            Ok(bytes.value())
        })
        .transpose()
}

pub(crate) fn manifest(der: &[u8]) -> Result<Vec<u8>> {
    let signed = parse(der)?;
    let bytes = content(&signed)?.context("CMS manifest content must be attached")?;
    manifest_size(bytes)?;
    Ok(bytes.to_vec())
}

fn is_algorithm(algorithm: &AlgorithmIdentifierOwned, oid: ObjectIdentifier) -> bool {
    algorithm.oid == oid
        && algorithm
            .parameters
            .as_ref()
            .is_none_or(|value| value == &Any::null())
}

fn issuer_and_serial(certificate: &Certificate) -> SignerIdentifier {
    let tbs = certificate.tbs_certificate();
    SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
        issuer: tbs.issuer().clone(),
        serial_number: tbs.serial_number().clone(),
    })
}

pub(super) fn signer_certificates<'a>(
    signed: &'a SignedData,
    signer: &'a SignerInfo,
) -> impl Iterator<Item = &'a Certificate> {
    signed
        .certificates
        .iter()
        .flat_map(|certificates| certificates.iter())
        .filter_map(move |choice| match choice {
            CertificateChoices::Certificate(certificate)
                if issuer_and_serial(certificate) == signer.sid =>
            {
                Some(certificate)
            }
            _ => None,
        })
}

fn checked_profile(signed: &SignedData, attached: bool) -> Result<&SignerInfo> {
    ensure!(
        signed.version == CmsVersion::V1,
        "unsupported CMS SignedData version"
    );
    ensure!(
        matches!(signed.digest_algorithms.as_slice(), [algorithm] if is_algorithm(algorithm, ID_SHA256)),
        "CMS requires SHA-256"
    );
    let bytes = content(signed)?;
    ensure!(
        bytes.is_some() == attached,
        "unexpected CMS attached or detached content"
    );
    let certificates = signed
        .certificates
        .as_ref()
        .context("CMS signer certificate is not embedded")?;
    ensure!(
        !certificates.is_empty(),
        "CMS signer certificate is not embedded"
    );
    if let Some(bytes) = bytes {
        manifest_size(bytes)?;
        let [CertificateChoices::Certificate(cert)] = certificates.as_slice() else {
            anyhow::bail!("CMS manifest requires one certificate");
        };
        public_key(cert)?;
    }
    ensure!(signed.crls.is_none(), "unsupported CMS fields");
    let [signer] = signed.signer_infos.0.as_slice() else {
        anyhow::bail!("CMS requires one signer");
    };
    ensure!(
        signer.version == CmsVersion::V1
            && matches!(signer.sid, SignerIdentifier::IssuerAndSerialNumber(_)),
        "unsupported CMS signer version"
    );
    ensure!(
        is_algorithm(&signer.digest_alg, ID_SHA256),
        "CMS signer requires SHA-256"
    );
    ensure!(
        is_algorithm(&signer.signature_algorithm, ID_RSA),
        "unsupported CMS signing profile"
    );
    ensure!(
        signer.signature.as_bytes().len() == RSA_BYTES
            && signer.signed_attrs.is_none()
            && signer.unsigned_attrs.is_none(),
        "unsupported CMS signature length or attributes"
    );
    Ok(signer)
}

#[cfg(test)]
fn validate(der: &[u8]) -> Result<()> {
    checked_profile(&parse(der)?, false)?;
    Ok(())
}

pub(crate) fn embedded(der: &[u8]) -> Result<Vec<Certificate>> {
    let signed = parse(der)?;
    checked_profile(&signed, content(&signed)?.is_some())?;
    let certificates = signed
        .certificates
        .context("CMS has no embedded certificate")?;
    certificates
        .into_iter()
        .map(|choice| match choice {
            CertificateChoices::Certificate(cert) => Ok(cert),
            _ => anyhow::bail!("unsupported CMS certificate type"),
        })
        .collect()
}

pub(crate) fn fingerprint(certificate: &Certificate) -> Result<String> {
    Ok(hex(
        digest::digest(&digest::SHA256, &certificate.to_der()?).as_ref()
    ))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn public_key(certificate: &Certificate) -> Result<&[u8]> {
    #[derive(der::Sequence)]
    struct RsaPublicKey<'a> {
        modulus: der::asn1::UintRef<'a>,
        exponent: der::asn1::UintRef<'a>,
    }

    let spki = certificate.tbs_certificate().subject_public_key_info();
    ensure!(
        is_algorithm(&spki.algorithm, ID_RSA),
        "signatures require an RSA-3072 certificate"
    );
    let bytes = spki
        .subject_public_key
        .as_bytes()
        .context("invalid RSA public key")?;
    let rsa = RsaPublicKey::from_der(bytes)?;
    let modulus = rsa.modulus.as_bytes();
    ensure!(
        modulus.len() == RSA_BYTES && modulus[0] & 0x80 != 0,
        "signatures require an RSA-3072 certificate"
    );
    Ok(bytes)
}

pub(crate) fn sign_manifest(
    content: &[u8],
    key: &SigningKey,
    certificate: &Certificate,
) -> Result<Vec<u8>> {
    manifest_size(content)?;
    sign_content(content, key, certificate, true)
}

fn sign_content(
    content: &[u8],
    key: &SigningKey,
    certificate: &Certificate,
    attached: bool,
) -> Result<Vec<u8>> {
    ensure!(
        public_key(certificate)? == key.0.public().as_ref(),
        "signing key does not match certificate"
    );
    let mut signature = vec![0; RSA_BYTES];
    key.0
        .sign(
            &signature::RSA_PKCS1_SHA256,
            &SystemRandom::new(),
            content,
            &mut signature,
        )
        .map_err(|_| anyhow::anyhow!("create RSA signature"))?;
    let digest = AlgorithmIdentifierOwned {
        oid: ID_SHA256,
        parameters: Some(Any::null()),
    };
    let signed = SignedData {
        version: CmsVersion::V1,
        digest_algorithms: [digest.clone()].try_into()?,
        encap_content_info: EncapsulatedContentInfo {
            econtent_type: ID_DATA,
            econtent: attached
                .then(|| Any::new(Tag::OctetString, content))
                .transpose()?,
        },
        certificates: Some(vec![CertificateChoices::Certificate(certificate.clone())]),
        crls: None,
        signer_infos: SignerInfos(
            [SignerInfo {
                version: CmsVersion::V1,
                sid: issuer_and_serial(certificate),
                digest_alg: digest,
                signed_attrs: None,
                signature_algorithm: AlgorithmIdentifierOwned {
                    oid: ID_RSA,
                    parameters: Some(Any::null()),
                },
                signature: OctetString::new(signature)?,
                unsigned_attrs: None,
            }]
            .try_into()?,
        ),
    };
    Ok(ContentInfo {
        content_type: ID_SIGNED_DATA,
        content: Any::encode_from(&signed)?,
    }
    .to_der()?)
}

pub(crate) fn verify(
    content: &[u8],
    der: &[u8],
    trusted: &[Certificate],
    kind: ComponentType,
) -> Result<String> {
    verify_content(content, der, trusted, kind, false)
}

pub(crate) fn verify_manifest(
    content: &[u8],
    der: &[u8],
    trusted: &[Certificate],
    kind: ComponentType,
) -> Result<String> {
    verify_content(content, der, trusted, kind, true)
}

fn verify_content(
    bytes: &[u8],
    der: &[u8],
    trusted: &[Certificate],
    kind: ComponentType,
    attached: bool,
) -> Result<String> {
    let signed = parse(der)?;
    let signer = checked_profile(&signed, attached)?;
    ensure!(
        !attached || content(&signed)? == Some(bytes),
        "CMS manifest content mismatch"
    );
    for certificate in signer_certificates(&signed, signer) {
        if !trusted.contains(certificate) {
            continue;
        }
        if let Ok(key) = public_key(certificate) {
            if signature::UnparsedPublicKey::new(&signature::RSA_PKCS1_2048_8192_SHA256, key)
                .verify(bytes, signer.signature.as_bytes())
                .is_ok()
            {
                return fingerprint(certificate);
            }
        }
    }
    anyhow::bail!("CMS signature has no valid trusted {:?} signer", kind)
}

#[cfg(test)]
#[path = "../../tests/common/mod.rs"]
pub(crate) mod fixtures;

#[cfg(test)]
mod tests {
    use super::*;

    use super::fixtures;

    fn sign(
        content: &[u8],
        key: &PKey<openssl::pkey::Private>,
        certificate: &X509,
    ) -> Result<Vec<u8>> {
        super::sign_content(
            content,
            &SigningKey::from_pem(&key.private_key_to_pem_pkcs8()?)?,
            &fixtures::tpk_cert(certificate),
            false,
        )
    }

    fn sign_manifest(
        content: &[u8],
        key: &PKey<openssl::pkey::Private>,
        certificate: &X509,
    ) -> Result<Vec<u8>> {
        super::sign_manifest(
            content,
            &SigningKey::from_pem(&key.private_key_to_pem_pkcs8()?)?,
            &fixtures::tpk_cert(certificate),
        )
    }

    fn verify(content: &[u8], der: &[u8], trusted: &[X509], kind: ComponentType) -> Result<String> {
        super::verify(
            content,
            der,
            &trusted.iter().map(fixtures::tpk_cert).collect::<Vec<_>>(),
            kind,
        )
    }

    fn verify_manifest(
        content: &[u8],
        der: &[u8],
        trusted: &[X509],
        kind: ComponentType,
    ) -> Result<String> {
        super::verify_manifest(
            content,
            der,
            &trusted.iter().map(fixtures::tpk_cert).collect::<Vec<_>>(),
            kind,
        )
    }

    fn fingerprint(certificate: &X509) -> Result<String> {
        super::fingerprint(&fixtures::tpk_cert(certificate))
    }

    const SIGNED_DATA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 1, 7, 2];
    const SHA256: &[u8] = &[0x60, 0x86, 0x48, 1, 0x65, 3, 4, 2, 1];

    fn field<'a>(input: &mut &'a [u8], tag: u8) -> Result<&'a [u8]> {
        use der::Reader;
        let mut reader = der::SliceReader::new(input)?;
        let field = der::AnyRef::decode(&mut reader)?;
        ensure!(
            field.tag() == Tag::from_der(&[tag])?,
            "unexpected CMS field"
        );
        *input = &input[usize::try_from(reader.position())?..];
        Ok(field.value())
    }

    fn signed_data(der: &[u8]) -> Result<&[u8]> {
        let mut bytes = der;
        let mut content = field(&mut bytes, 0x30)?;
        ensure!(bytes.is_empty(), "trailing CMS data");
        ensure!(
            field(&mut content, 6)? == SIGNED_DATA,
            "CMS is not SignedData"
        );
        let mut explicit = field(&mut content, 0xa0)?;
        ensure!(content.is_empty(), "unexpected CMS content");
        let signed = field(&mut explicit, 0x30)?;
        ensure!(explicit.is_empty(), "unexpected CMS SignedData");
        Ok(signed)
    }

    use openssl::{
        cms::{CMSOptions, CmsContentInfo},
        ec::{EcGroup, EcKey},
        nid::Nid,
        pkcs7::{Pkcs7, Pkcs7Flags},
        pkey::PKey,
        rsa::Rsa,
        stack::Stack,
        x509::X509,
    };

    #[test]
    fn verifies_exact_content_pinned_signer_and_role() {
        let (certificate, key) = fixtures::signer();
        let content = b"{ \"version\": 1 }\n";
        let der = sign(content, &key, &certificate).unwrap();
        let trusted = [certificate.clone()];
        assert_eq!(
            verify(content, &der, &trusted, ComponentType::App).unwrap(),
            fingerprint(&certificate).unwrap()
        );
        assert!(verify(b"{\"version\":1}", &der, &trusted, ComponentType::App).is_err());
        assert!(verify(content, &der, &[], ComponentType::App).is_err());
        let (wrong, wrong_key) = fixtures::signer();
        assert!(verify(content, &der, &[wrong], ComponentType::App).is_err());
        assert!(sign(content, &wrong_key, &certificate).is_err());
        let (os_certificate, os_key) =
            fixtures::certificate(PKey::from_rsa(Rsa::generate(3072).unwrap()).unwrap());
        assert!(verify(
            content,
            &der,
            std::slice::from_ref(&os_certificate),
            ComponentType::Os
        )
        .is_err());
        let der = sign(content, &os_key, &os_certificate).unwrap();
        verify(content, &der, &[os_certificate], ComponentType::Os).unwrap();
    }

    #[test]
    fn rejects_unsupported_cms_profiles() {
        let (certificate, key) = fixtures::signer();
        let certs = Stack::new().unwrap();
        for flags in [
            Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY,
            Pkcs7Flags::DETACHED | Pkcs7Flags::BINARY,
            Pkcs7Flags::DETACHED | Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY | Pkcs7Flags::NOCERTS,
        ] {
            let der = Pkcs7::sign(&certificate, &key, &certs, b"manifest", flags)
                .unwrap()
                .to_der()
                .unwrap();
            assert!(validate(&der).is_err());
        }
        let der = fixtures::sign(b"manifest", &certificate, &key);
        assert!(validate(&[der.clone(), vec![0]].concat()).is_err());
        assert!(validate(&der[..der.len() - 1]).is_err());
        let mut wrong_digest = der.clone();
        let offset = wrong_digest
            .windows(SHA256.len())
            .position(|window| window == SHA256)
            .unwrap();
        wrong_digest[offset + SHA256.len() - 1] = 2;
        assert!(validate(&wrong_digest).is_err());
        let mut wrong_version = der.clone();
        let offset = wrong_version
            .windows(3)
            .position(|window| window == [2, 1, 1])
            .unwrap();
        wrong_version[offset + 2] = 2;
        assert!(validate(&wrong_version).is_err());
        let group = EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
        let (certificate, key) =
            fixtures::certificate(PKey::from_ec_key(EcKey::generate(&group).unwrap()).unwrap());
        assert!(sign(b"manifest", &key, &certificate).is_err());
        assert!(validate(&fixtures::sign(b"manifest", &certificate, &key)).is_err());
        let (certificate, key) =
            fixtures::certificate(PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap());
        assert!(sign(b"manifest", &key, &certificate).is_err());
    }
    #[test]
    fn attached_manifest_verifies_original_content_and_pinned_certificate() {
        let (certificate, key) = fixtures::signer();
        let content = b"{ \"version\": 1 }\r\n";
        let der = sign_manifest(content, &key, &certificate).unwrap();
        let trusted = std::slice::from_ref(&certificate);
        assert_eq!(manifest(&der).unwrap(), content);
        assert_eq!(
            verify_manifest(content, &der, trusted, ComponentType::App).unwrap(),
            fingerprint(&certificate).unwrap()
        );
        assert!(verify_manifest(b"{\"version\":1}", &der, trusted, ComponentType::App).is_err());
        assert!(verify_manifest(content, &der, &[], ComponentType::App).is_err());
        let (wrong_certificate, wrong_key) = fixtures::signer();
        assert!(verify_manifest(content, &der, &[wrong_certificate], ComponentType::App).is_err());
        assert!(sign_manifest(content, &wrong_key, &certificate).is_err());
        let mut output = Vec::new();
        CmsContentInfo::from_der(&der)
            .unwrap()
            .verify(
                None,
                None,
                None,
                Some(&mut output),
                CMSOptions::NO_SIGNER_CERT_VERIFY | CMSOptions::BINARY,
            )
            .unwrap();
        assert_eq!(output, content);
        let mut corrupted = der;
        *corrupted.last_mut().unwrap() ^= 1;
        assert_eq!(manifest(&corrupted).unwrap(), content);
        assert!(verify_manifest(content, &corrupted, trusted, ComponentType::App).is_err());
    }

    #[test]
    fn attached_and_detached_profiles_cannot_be_confused() {
        let (certificate, key) = fixtures::signer();
        let content = b"manifest";
        let attached = sign_manifest(content, &key, &certificate).unwrap();
        let detached = sign(content, &key, &certificate).unwrap();
        let trusted = std::slice::from_ref(&certificate);
        assert!(validate(&attached).is_err());
        assert!(verify(content, &attached, trusted, ComponentType::App).is_err());
        assert!(manifest(&detached).is_err());
        assert!(verify_manifest(content, &detached, trusted, ComponentType::App).is_err());
        assert_eq!(embedded(&attached).unwrap().len(), 1);
        assert_eq!(embedded(&detached).unwrap().len(), 1);
        let (extra, _) = fixtures::signer();
        let mut certificates = Stack::new().unwrap();
        certificates.push(extra).unwrap();
        for (flags, attached) in [
            (Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY, true),
            (
                Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY | Pkcs7Flags::DETACHED,
                false,
            ),
        ] {
            let der = Pkcs7::sign(&certificate, &key, &certificates, content, flags)
                .unwrap()
                .to_der()
                .unwrap();
            if attached {
                assert_eq!(manifest(&der).unwrap(), content);
                assert!(verify_manifest(content, &der, trusted, ComponentType::App).is_err());
            } else {
                verify(content, &der, trusted, ComponentType::App).unwrap();
            }
        }
    }

    #[test]
    fn attached_verification_rejects_attributes_and_unsupported_profiles() {
        let (certificate, key) = fixtures::signer();
        let content = b"manifest";
        let trusted = std::slice::from_ref(&certificate);
        for flags in [
            Pkcs7Flags::BINARY,
            Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY | Pkcs7Flags::NOCERTS,
        ] {
            let der = Pkcs7::sign(&certificate, &key, &Stack::new().unwrap(), content, flags)
                .unwrap()
                .to_der()
                .unwrap();
            assert_eq!(manifest(&der).unwrap(), content);
            assert!(verify_manifest(content, &der, trusted, ComponentType::App).is_err());
        }
        let der = sign_manifest(content, &key, &certificate).unwrap();
        let mut wrong_digest = der.clone();
        let offset = wrong_digest
            .windows(SHA256.len())
            .position(|bytes| bytes == SHA256)
            .unwrap();
        wrong_digest[offset + SHA256.len() - 1] = 2;
        assert_eq!(manifest(&wrong_digest).unwrap(), content);
        assert!(verify_manifest(content, &wrong_digest, trusted, ComponentType::App).is_err());
        let mut wrong_version = der;
        let offset = wrong_version
            .windows(3)
            .position(|bytes| bytes == [2, 1, 1])
            .unwrap();
        wrong_version[offset + 2] = 2;
        assert!(verify_manifest(content, &wrong_version, trusted, ComponentType::App).is_err());
        for key in [
            PKey::from_rsa(Rsa::generate(2048).unwrap()).unwrap(),
            PKey::from_ec_key(
                EcKey::generate(&EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap()).unwrap(),
            )
            .unwrap(),
        ] {
            let (certificate, key) = fixtures::certificate(key);
            assert!(sign_manifest(content, &key, &certificate).is_err());
            let der = Pkcs7::sign(
                &certificate,
                &key,
                &Stack::new().unwrap(),
                content,
                Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY,
            )
            .unwrap()
            .to_der()
            .unwrap();
            assert_eq!(manifest(&der).unwrap(), content);
            assert!(verify_manifest(content, &der, &[certificate], ComponentType::App).is_err());
        }
    }

    fn der_field(tag: u8, content: &[u8]) -> Vec<u8> {
        Any::new(Tag::from_der(&[tag]).unwrap(), content)
            .unwrap()
            .to_der()
            .unwrap()
    }

    #[test]
    fn rejects_malformed_der_and_multiple_signers() {
        let (certificate, key) = fixtures::signer();
        let content = b"manifest";
        let der = sign_manifest(content, &key, &certificate).unwrap();
        assert!(manifest(&[der.as_slice(), &[0]].concat()).is_err());
        assert!(manifest(&der[..der.len() - 1]).is_err());
        let mut body = der.as_slice();
        let body = field(&mut body, 0x30).unwrap();
        assert!(manifest(&[&[0x30, 0x80], body, &[0, 0]].concat()).is_err());
        let count = usize::from(der[1] & 0x7f);
        assert!(manifest(&[&[0x30, 0x80 | (count + 1) as u8, 0], &der[2..]].concat()).is_err());
        let mut signed = signed_data(&der).unwrap();
        let original = signed;
        field(&mut signed, 2).unwrap();
        field(&mut signed, 0x31).unwrap();
        field(&mut signed, 0x30).unwrap();
        field(&mut signed, 0xa0).unwrap();
        let prefix = &original[..original.len() - signed.len()];
        let signers = field(&mut signed, 0x31).unwrap();
        let signed = der_field(
            0x30,
            &[prefix, &der_field(0x31, &[signers, signers].concat())].concat(),
        );
        let multiple = der_field(
            0x30,
            &[der_field(6, SIGNED_DATA), der_field(0xa0, &signed)].concat(),
        );
        let trusted = std::slice::from_ref(&certificate);
        assert!(verify_manifest(content, &multiple, trusted, ComponentType::App).is_err());

        let with_crls = der_field(
            0x30,
            &[prefix, &[0xa1, 0], &der_field(0x31, signers)].concat(),
        );
        let with_crls = der_field(
            0x30,
            &[der_field(6, SIGNED_DATA), der_field(0xa0, &with_crls)].concat(),
        );
        assert!(verify_manifest(content, &with_crls, trusted, ComponentType::App).is_err());

        let mut signer = signers;
        let fields = field(&mut signer, 0x30).unwrap();
        let with_attributes = der_field(0x31, &der_field(0x30, &[fields, &[0xa1, 0]].concat()));
        let with_attributes = der_field(0x30, &[prefix, &with_attributes].concat());
        let with_attributes = der_field(
            0x30,
            &[der_field(6, SIGNED_DATA), der_field(0xa0, &with_attributes)].concat(),
        );
        assert!(verify_manifest(content, &with_attributes, trusted, ComponentType::App).is_err());
    }
    #[test]
    fn manifest_content_must_be_nonempty_and_bounded() {
        let (certificate, key) = fixtures::signer();
        let oversized = vec![0; crate::tpk::MAX_MANIFEST as usize + 1];
        for content in [b"".as_slice(), oversized.as_slice()] {
            assert!(sign_manifest(content, &key, &certificate).is_err());
            let der = Pkcs7::sign(
                &certificate,
                &key,
                &Stack::new().unwrap(),
                content,
                Pkcs7Flags::NOATTR | Pkcs7Flags::BINARY,
            )
            .unwrap()
            .to_der()
            .unwrap();
            assert!(manifest(&der).is_err());
            assert!(verify_manifest(
                content,
                &der,
                std::slice::from_ref(&certificate),
                ComponentType::App
            )
            .is_err());
        }
    }
}
