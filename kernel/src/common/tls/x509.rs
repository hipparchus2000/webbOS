//! Minimal X.509 certificate parsing and chain verification.
//!
//! Only what TLS client authentication of a server needs: DER TLV
//! walking, TBS/subject/issuer/validity/SPKI extraction, SAN + CN
//! hostname matching, and RSA signature verification (PKCS#1 v1.5
//! and RSASSA-PSS, SHA-256/384/512). ECDSA chains are rejected
//! loudly — the kernel has no elliptic-curve verification.
//!
//! Every parse is bounds-checked; a malformed certificate fails
//! closed with `X509Error`, never a panic. Trust anchors are the
//! Mozilla root store, plus the TEST-ONLY CA (`test_ca.rs`) only
//! when the off-by-default `test-ca` feature is compiled in.

use alloc::string::String;
use alloc::vec::Vec;
use crate::crypto::rsa::{self, RsaHash, RsaPublicKey};

/// Errors from certificate parsing / verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum X509Error {
    Malformed,
    UnexpectedTag,
    UnexpectedEof,
    UnsupportedAlgorithm,
    UnsupportedSignatureScheme,
    BadSignature,
    ChainDoesNotTerminateAtAnchor,
    IssuerMismatch,
    NotCa,
    Expired,
    NotYetValid,
    HostnameMismatch,
    /// Extended key usage present but does not permit this use
    /// (Stage 76: leaf without serverAuth, OCSP responder
    /// without OCSP-signing).
    WrongKeyUsage,
}

/// OID value bytes (without tag/length) for the algorithms we know.
mod oid {
    pub const RSA_ENCRYPTION: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x01];
    pub const SHA256_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b];
    pub const SHA384_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0c];
    pub const SHA512_WITH_RSA: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0d];
    pub const RSASSA_PSS: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0a];
    pub const MGF1: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x08];
    pub const SHA256: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
    pub const SHA384: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
    pub const SHA512: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
    pub const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    pub const ECDSA_SHA384: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x03];
    pub const ECDSA_SHA512: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x04];
    pub const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    pub const CURVE_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    pub const CURVE_P384: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x22];
    pub const CURVE_P521: &[u8] = &[0x2b, 0x81, 0x04, 0x00, 0x23];
    pub const COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
    pub const SAN: &[u8] = &[0x55, 0x1d, 0x11];
    pub const BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
    pub const EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
    /// authorityInfoAccess 1.3.6.1.5.5.7.1.1
    pub const AIA: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x01];
    /// cRLDistributionPoints 2.5.29.31
    pub const CDP: &[u8] = &[0x55, 0x1d, 0x1f];
    /// id-ad-ocsp 1.3.6.1.5.5.7.48.1 (AIA access method)
    pub const AD_OCSP: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01];
}

/// EKU purpose OIDs (value bytes) checked by this kernel.
pub mod eku {
    /// anyExtendedKeyUsage 2.5.29.37.0
    pub const ANY: &[u8] = &[0x55, 0x1d, 0x25, 0x00];
    /// serverAuth 1.3.6.1.5.5.7.3.1
    pub const SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
    /// clientAuth 1.3.6.1.5.5.7.3.2
    pub const CLIENT_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];
    /// OCSP signing 1.3.6.1.5.5.7.3.9
    pub const OCSP_SIGNING: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x09];
}

/// Signature scheme of a certificate or CertificateVerify message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SigScheme {
    RsaPkcs1(RsaHash),
    RsaPss(RsaHash, usize), // hash, salt length
    Ecdsa(RsaHash),
}

/// Parsed public key (RSA only; anything else is Unsupported).
#[derive(Debug, Clone)]
pub enum PublicKey {
    Rsa(RsaPublicKey),
    /// EC point, uncompressed 0x04||X||Y.
    Ec(crate::crypto::ecdsa::Curve, Vec<u8>),
    Unsupported,
}

/// A parsed X.509 certificate (owned copies of the fields TLS needs).
#[derive(Debug, Clone)]
pub struct Certificate {
    /// Full DER encoding (kept for fingerprinting / anchor compare).
    pub der: Vec<u8>,
    /// Raw TBS bytes — what the signature covers.
    pub tbs: Vec<u8>,
    pub signature_scheme: SigScheme,
    pub signature: Vec<u8>,
    pub issuer: Vec<u8>,
    pub subject: Vec<u8>,
    /// Certificate serial number (DER INTEGER contents, Stage 75
    /// revocation checks compare against CRL/OCSP serials).
    pub serial: Vec<u8>,
    pub not_before: u64,
    pub not_after: u64,
    pub public_key: PublicKey,
    pub san_dns: Vec<String>,
    pub san_ip: Vec<[u8; 4]>,
    pub common_name: String,
    /// basicConstraints cA value; None if the extension is absent.
    pub is_ca: Option<bool>,
    /// extKeyUsage purposes (OID value bytes); None if absent
    /// (absent = unrestricted, per RFC 5280).
    pub ext_key_usage: Option<Vec<Vec<u8>>>,
    /// OCSP responder URIs from authorityInfoAccess (Stage 76
    /// revocation fetching).
    pub ocsp_urls: Vec<String>,
    /// CRL distribution point URIs (Stage 76 revocation fetching).
    pub crl_urls: Vec<String>,
    /// subjectPublicKey BIT STRING contents (the raw key bytes;
    /// OCSP CertID issuerKeyHash is the hash of exactly this).
    pub spki_bits: Vec<u8>,
}

impl Certificate {
    /// True when EKU is absent (unrestricted) or lists `purpose`
    /// (or anyEKU).
    pub fn eku_allows(&self, purpose: &[u8]) -> bool {
        match &self.ext_key_usage {
            None => true,
            Some(list) => list.iter().any(|o| o == purpose || o == eku::ANY),
        }
    }
    /// True only when EKU is present AND lists `purpose`
    /// explicitly (delegated OCSP responders must carry the
    /// OCSP-signing EKU — absence is not permission there).
    pub fn eku_has(&self, purpose: &[u8]) -> bool {
        match &self.ext_key_usage {
            None => false,
            Some(list) => list.iter().any(|o| o == purpose),
        }
    }
}

/// Minimal DER reader: bounds-checked TLV walking.
struct Der<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Der<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// Read one TLV: returns (tag, value slice). Tag must be a single
    /// byte (no multi-byte tags in X.509).
    fn read_tlv(&mut self) -> Result<(u8, &'a [u8]), X509Error> {
        if self.remaining() < 2 {
            return Err(X509Error::UnexpectedEof);
        }
        let tag = self.buf[self.pos];
        self.pos += 1;
        let len_byte = self.buf[self.pos];
        self.pos += 1;
        let len: usize = if len_byte & 0x80 == 0 {
            len_byte as usize
        } else {
            let nbytes = (len_byte & 0x7f) as usize;
            if nbytes == 0 || nbytes > 2 || self.remaining() < nbytes {
                return Err(X509Error::Malformed);
            }
            let mut len = 0usize;
            for _ in 0..nbytes {
                len = (len << 8) | self.buf[self.pos] as usize;
                self.pos += 1;
            }
            len
        };
        if self.remaining() < len {
            return Err(X509Error::UnexpectedEof);
        }
        let value = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok((tag, value))
    }

    /// Read a TLV and require a specific tag; returns the value.
    fn expect(&mut self, tag: u8) -> Result<&'a [u8], X509Error> {
        let (t, v) = self.read_tlv()?;
        if t != tag {
            return Err(X509Error::UnexpectedTag);
        }
        Ok(v)
    }

    /// Read a SEQUENCE's contents as a sub-reader.
    fn seq(&mut self) -> Result<Der<'a>, X509Error> {
        let v = self.expect(0x30)?;
        Ok(Der::new(v))
    }
}

fn oid_to_hash(oid_bytes: &[u8]) -> Result<RsaHash, X509Error> {
    if oid_bytes == oid::SHA256 {
        Ok(RsaHash::Sha256)
    } else if oid_bytes == oid::SHA384 {
        Ok(RsaHash::Sha384)
    } else if oid_bytes == oid::SHA512 {
        Ok(RsaHash::Sha512)
    } else {
        Err(X509Error::UnsupportedAlgorithm)
    }
}

/// Parse an AlgorithmIdentifier value: (OID bytes, optional params).
fn parse_alg_id(value: &[u8]) -> Result<(&[u8], Option<&[u8]>), X509Error> {
    let mut r = Der::new(value);
    let alg_oid = r.expect(0x06)?;
    let params = if r.is_empty() {
        None
    } else {
        let (_, p) = r.read_tlv()?;
        Some(p)
    };
    Ok((alg_oid, params))
}

/// Parse an RSASSA-PSS parameters SEQUENCE (RFC 8017 §A.2.3).
/// Returns (hash, salt_len). Defaults: hash SHA-1 (rejected),
/// salt length 20. MGF must be MGF1 with the same hash.
fn parse_pss_params(params: Option<&[u8]>) -> Result<(RsaHash, usize), X509Error> {
    let Some(p) = params else {
        return Err(X509Error::UnsupportedAlgorithm); // no params: SHA-1 defaults
    };
    let mut r = Der::new(p);
    let mut hash = None;
    let mut salt_len = 20usize;
    while !r.is_empty() {
        let (tag, v) = r.read_tlv()?;
        match tag {
            0xa0 => {
                // hashAlgorithm [0] EXPLICIT AlgorithmIdentifier
                let mut inner = Der::new(v);
                let alg_value = inner.expect(0x30)?;
                let (alg_oid, _) = parse_alg_id(alg_value)?;
                hash = Some(oid_to_hash(alg_oid)?);
            }
            0xa1 => {
                // maskGenAlgorithm [1] EXPLICIT — must be MGF1(hash)
                let mut inner = Der::new(v);
                let alg_value = inner.expect(0x30)?;
                let (mgf_oid, mgf_params) = parse_alg_id(alg_value)?;
                if mgf_oid != oid::MGF1 {
                    return Err(X509Error::UnsupportedAlgorithm);
                }
                if let Some(mp) = mgf_params {
                    let mut m = Der::new(mp);
                    let mgf_hash_oid = m.expect(0x06)?;
                    let mgf_hash = oid_to_hash(mgf_hash_oid)?;
                    if Some(mgf_hash) != hash && hash.is_some() {
                        return Err(X509Error::UnsupportedAlgorithm);
                    }
                    if hash.is_none() {
                        hash = Some(mgf_hash);
                    }
                }
            }
            0xa2 => {
                // saltLength [2] EXPLICIT INTEGER
                let mut inner = Der::new(v);
                let int_bytes = inner.expect(0x02)?;
                let mut n = 0usize;
                for &b in int_bytes {
                    n = n
                        .checked_mul(256)
                        .and_then(|x| x.checked_add(b as usize))
                        .ok_or(X509Error::Malformed)?;
                }
                salt_len = n;
            }
            _ => {} // trailerField [3] and anything else: ignore
        }
    }
    let hash = hash.ok_or(X509Error::UnsupportedAlgorithm)?;
    Ok((hash, salt_len))
}

pub fn parse_sig_scheme(alg_value: &[u8]) -> Result<SigScheme, X509Error> {
    let (alg_oid, params) = parse_alg_id(alg_value)?;
    if alg_oid == oid::SHA256_WITH_RSA {
        Ok(SigScheme::RsaPkcs1(RsaHash::Sha256))
    } else if alg_oid == oid::SHA384_WITH_RSA {
        Ok(SigScheme::RsaPkcs1(RsaHash::Sha384))
    } else if alg_oid == oid::SHA512_WITH_RSA {
        Ok(SigScheme::RsaPkcs1(RsaHash::Sha512))
    } else if alg_oid == oid::RSASSA_PSS {
        let (hash, salt_len) = parse_pss_params(params)?;
        Ok(SigScheme::RsaPss(hash, salt_len))
    } else if alg_oid == oid::ECDSA_SHA256 {
        Ok(SigScheme::Ecdsa(RsaHash::Sha256))
    } else if alg_oid == oid::ECDSA_SHA384 {
        Ok(SigScheme::Ecdsa(RsaHash::Sha384))
    } else if alg_oid == oid::ECDSA_SHA512 {
        Ok(SigScheme::Ecdsa(RsaHash::Sha512))
    } else {
        Err(X509Error::UnsupportedAlgorithm)
    }
}

/// Parse a BIT STRING value: first byte is the unused-bits count.
fn bit_string_contents(value: &[u8]) -> Result<&[u8], X509Error> {
    if value.is_empty() || value[0] != 0 {
        return Err(X509Error::Malformed);
    }
    Ok(&value[1..])
}

/// Days from civil date (Howard Hinnant's algorithm), for time math.
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp as i64 + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Parse UTCTime / GeneralizedTime into Unix seconds (UTC, 'Z' only).
fn parse_time(tag: u8, value: &[u8]) -> Result<u64, X509Error> {
    let s = core::str::from_utf8(value).map_err(|_| X509Error::Malformed)?;
    let digits = |a: usize, b: usize| -> Result<u32, X509Error> {
        s.get(a..b)
            .and_then(|x| x.parse::<u32>().ok())
            .ok_or(X509Error::Malformed)
    };
    let (year, mo, d, h, mi, sec) = match tag {
        0x17 => {
            // UTCTime YYMMDDHHMMSSZ
            if s.len() < 13 || !s.ends_with('Z') {
                return Err(X509Error::Malformed);
            }
            let yy = digits(0, 2)?;
            let year = if yy < 50 { 2000 + yy } else { 1900 + yy };
            (
                year,
                digits(2, 4)?,
                digits(4, 6)?,
                digits(6, 8)?,
                digits(8, 10)?,
                digits(10, 12)?,
            )
        }
        0x18 => {
            // GeneralizedTime YYYYMMDDHHMMSSZ
            if s.len() < 15 || !s.ends_with('Z') {
                return Err(X509Error::Malformed);
            }
            (
                digits(0, 4)?,
                digits(4, 6)?,
                digits(6, 8)?,
                digits(8, 10)?,
                digits(10, 12)?,
                digits(12, 14)?,
            )
        }
        _ => return Err(X509Error::UnexpectedTag),
    };
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return Err(X509Error::Malformed);
    }
    let days = days_from_civil(year as i64, mo, d);
    Ok((days * 86400 + h as i64 * 3600 + mi as i64 * 60 + sec as i64) as u64)
}

/// Extract the commonName (OID 2.5.4.3) from a Name value.
fn extract_cn(name_value: &[u8]) -> String {
    let mut r = Der::new(name_value);
    while !r.is_empty() {
        let Ok((tag, set_value)) = r.read_tlv() else {
            break;
        };
        if tag != 0x31 {
            continue;
        }
        let mut s = Der::new(set_value);
        while !s.is_empty() {
            let Ok(mut atv) = s.seq() else { break };
            let Ok(oid_bytes) = atv.expect(0x06) else {
                break;
            };
            if oid_bytes != oid::COMMON_NAME {
                continue;
            }
            // Value: any string tag — take the raw bytes as UTF-8.
            let Ok((_vtag, vbytes)) = atv.read_tlv() else {
                break;
            };
            if let Ok(text) = core::str::from_utf8(vbytes) {
                return String::from(text);
            }
        }
    }
    String::new()
}

/// Parse the SAN extension value (OCTET STRING wrapping a SEQUENCE
/// of GeneralNames) into (dns names, ipv4 addresses).
fn parse_san(ext_value: &[u8]) -> (Vec<String>, Vec<[u8; 4]>) {
    let mut dns = Vec::new();
    let mut ips = Vec::new();
    let Ok(mut r) = Der::new(ext_value).seq() else {
        return (dns, ips);
    };
    while !r.is_empty() {
        let Ok((tag, v)) = r.read_tlv() else { break };
        match tag {
            0x82 => {
                // dNSName [2] IA5String
                if let Ok(text) = core::str::from_utf8(v) {
                    dns.push(String::from(text));
                }
            }
            0x87 => {
                // iPAddress [7] OCTET STRING, 4 bytes for IPv4
                if v.len() == 4 {
                    ips.push([v[0], v[1], v[2], v[3]]);
                }
            }
            _ => {}
        }
    }
    (dns, ips)
}


/// Parse extKeyUsage value: SEQUENCE OF OID.
fn parse_eku(ext_value: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut r = Der::new(ext_value).seq().ok()?;
    let mut out = Vec::new();
    while !r.is_empty() {
        let (tag, v) = r.read_tlv().ok()?;
        if tag == 0x06 {
            out.push(v.to_vec());
        }
    }
    Some(out)
}

/// Parse authorityInfoAccess: SEQUENCE OF AccessDescription
/// { accessMethod OID, accessLocation GeneralName }. Collect the
/// URI ([6] IA5String) of every OCSP description.
fn parse_aia_ocsp(ext_value: &[u8]) -> Vec<String> {
    let mut urls = Vec::new();
    let Ok(mut r) = Der::new(ext_value).seq() else {
        return urls;
    };
    while !r.is_empty() {
        let Ok(mut desc) = r.seq() else { break };
        let Ok(method) = desc.expect(0x06) else { break };
        let Ok((tag, loc)) = desc.read_tlv() else { break };
        if method == oid::AD_OCSP && tag == 0x86 {
            if let Ok(uri) = core::str::from_utf8(loc) {
                if uri.len() <= 512 {
                    urls.push(String::from(uri));
                }
            }
        }
    }
    urls
}

/// Collect every [6] URI inside a cRLDistributionPoints value.
/// The nesting (DistributionPoint [0] -> name [0] -> GeneralNames
/// -> [6] URI) is walked generically with a depth bound rather
/// than hard-coding each layer; only IA5 URI leaves are taken.
fn parse_cdp_uris(ext_value: &[u8]) -> Vec<String> {
    fn walk(buf: &[u8], depth: usize, out: &mut Vec<String>) {
        if depth > 6 || out.len() >= 8 {
            return;
        }
        let mut r = Der::new(buf);
        while !r.is_empty() {
            let Ok((tag, v)) = r.read_tlv() else { return };
            if tag == 0x86 {
                if let Ok(uri) = core::str::from_utf8(v) {
                    if uri.len() <= 512 && uri.contains("://") {
                        out.push(String::from(uri));
                    }
                }
            } else if tag & 0x20 != 0 {
                // Constructed: recurse into the contents.
                walk(v, depth + 1, out);
            }
        }
    }
    let mut urls = Vec::new();
    walk(ext_value, 0, &mut urls);
    urls
}

/// Parse one DER certificate.
pub fn parse_certificate(der: &[u8]) -> Result<Certificate, X509Error> {
    let mut top = Der::new(der);
    let cert_value = top.expect(0x30)?;
    if !top.is_empty() {
        return Err(X509Error::Malformed); // trailing data
    }
    let mut cert = Der::new(cert_value);
    // The signature covers the DER encoding of TBSCertificate
    // INCLUDING its tag and length — capture the full TLV span,
    // not just the contents (the pre-fix code hashed the contents
    // only, so every real signature failed verification).
    let tbs_start = cert.pos;
    let tbs_value = cert.expect(0x30)?;
    let tbs = cert.buf[tbs_start..cert.pos].to_vec();
    let sig_alg_value = cert.expect(0x30)?;
    let signature_scheme = parse_sig_scheme(sig_alg_value)?;
    let sig_bitstring = cert.expect(0x03)?;
    let signature = bit_string_contents(sig_bitstring)?.to_vec();

    // TBSCertificate fields, in order.
    let mut tbs_r = Der::new(tbs_value);
    // Optional [0] EXPLICIT version.
    if !tbs_r.is_empty() && tbs_r.buf[tbs_r.pos] == 0xa0 {
        let (_, _) = tbs_r.read_tlv()?;
    }
    let serial = tbs_r.expect(0x02)?.to_vec();
    let _sig_alg2 = tbs_r.expect(0x30)?;
    let issuer = tbs_r.expect(0x30)?.to_vec();
    // validity SEQUENCE { notBefore, notAfter }
    let validity = tbs_r.seq()?;
    let mut validity = validity;
    let (nb_tag, nb_val) = validity.read_tlv()?;
    let not_before = parse_time(nb_tag, nb_val)?;
    let (na_tag, na_val) = validity.read_tlv()?;
    let not_after = parse_time(na_tag, na_val)?;
    let subject = tbs_r.expect(0x30)?.to_vec();
    // subjectPublicKeyInfo SEQUENCE { algorithm, subjectPublicKey }
    let spki_value = tbs_r.expect(0x30)?;
    let mut spki = Der::new(spki_value);
    let spki_alg_value = spki.expect(0x30)?;
    let (spki_oid, spki_params) = parse_alg_id(spki_alg_value)?;
    let spki_bitstring = spki.expect(0x03)?;
    let spki_bits = bit_string_contents(spki_bitstring)?;
    let spki_bits_owned = spki_bits.to_vec();
    let public_key = if spki_oid == oid::RSA_ENCRYPTION {
        let mut rsa_r = Der::new(spki_bits);
        let rsa_value = rsa_r.expect(0x30)?;
        let mut rsa = Der::new(rsa_value);
        let n_bytes = rsa.expect(0x02)?.to_vec();
        let e_bytes = rsa.expect(0x02)?.to_vec();
        PublicKey::Rsa(RsaPublicKey::from_be_bytes(&n_bytes, &e_bytes))
    } else if spki_oid == oid::EC_PUBLIC_KEY {
        let curve = match spki_params {
            Some(c) if c == oid::CURVE_P256 => Some(crate::crypto::ecdsa::Curve::P256),
            Some(c) if c == oid::CURVE_P384 => Some(crate::crypto::ecdsa::Curve::P384),
            Some(c) if c == oid::CURVE_P521 => Some(crate::crypto::ecdsa::Curve::P521),
            _ => None,
        };
        match curve {
            Some(curve) if spki_bits.len() == 1 + 2 * curve.coord_len()
                && spki_bits[0] == 0x04 =>
            {
                PublicKey::Ec(curve, spki_bits.to_vec())
            }
            _ => PublicKey::Unsupported,
        }
    } else {
        PublicKey::Unsupported
    };

    // Extensions [3] EXPLICIT — may be absent, and other optional
    // fields (issuerUniqueID / subjectUniqueID / extensions) follow
    // the SPKI in order; only [3] matters here.
    let mut san_dns = Vec::new();
    let mut san_ip = Vec::new();
    let mut is_ca: Option<bool> = None;
    let mut ext_key_usage: Option<Vec<Vec<u8>>> = None;
    let mut ocsp_urls: Vec<String> = Vec::new();
    let mut crl_urls: Vec<String> = Vec::new();
    while !tbs_r.is_empty() {
        let (tag, v) = tbs_r.read_tlv()?;
        if tag != 0xa3 {
            continue;
        }
        let mut exts_outer = Der::new(v);
        let exts_value = exts_outer.expect(0x30)?;
        let mut exts = Der::new(exts_value);
        while !exts.is_empty() {
            let mut ext = exts.seq()?;
            let ext_oid = ext.expect(0x06)?;
            // Optional BOOLEAN critical.
            if !ext.is_empty() && ext.buf[ext.pos] == 0x01 {
                let _ = ext.read_tlv()?;
            }
            let ext_value = ext.expect(0x04)?;
            if ext_oid == oid::SAN {
                let (d, i) = parse_san(ext_value);
                san_dns = d;
                san_ip = i;
            } else if ext_oid == oid::EXT_KEY_USAGE {
                ext_key_usage = parse_eku(ext_value);
            } else if ext_oid == oid::AIA {
                ocsp_urls = parse_aia_ocsp(ext_value);
            } else if ext_oid == oid::CDP {
                crl_urls = parse_cdp_uris(ext_value);
            } else if ext_oid == oid::BASIC_CONSTRAINTS {
                // value: SEQUENCE { BOOLEAN cA DEFAULT FALSE, ... }
                // cA TRUE is encoded 01 01 FF.
                is_ca = Some(
                    ext_value.len() >= 5
                        && ext_value[0] == 0x30
                        && ext_value[2] == 0x01
                        && ext_value[3] == 0x01
                        && ext_value[4] == 0xff,
                );
            }
        }
    }

    let common_name = extract_cn(&subject);
    Ok(Certificate {
        der: der.to_vec(),
        tbs,
        signature_scheme,
        signature,
        issuer,
        subject,
        serial,
        not_before,
        not_after,
        public_key,
        san_dns,
        san_ip,
        common_name,
        is_ca,
        ext_key_usage,
        ocsp_urls,
        crl_urls,
        spki_bits: spki_bits_owned,
    })
}

/// Verify one RSA signature over `tbs` with `key`.
fn verify_rsa_signature(
    scheme: SigScheme,
    key: &RsaPublicKey,
    tbs: &[u8],
    signature: &[u8],
) -> Result<(), X509Error> {
    let ok = match scheme {
        SigScheme::Ecdsa(_) => return Err(X509Error::UnsupportedSignatureScheme),
        SigScheme::RsaPkcs1(hash) => {
            let digest = hash.hash(tbs);
            rsa::pkcs1_v15_verify(key, hash, &digest, signature)
        }
        SigScheme::RsaPss(hash, salt_len) => {
            let digest = hash.hash(tbs);
            rsa::pss_verify(key, hash, &digest, signature, Some(salt_len))
        }
    };
    if ok {
        Ok(())
    } else {
        Err(X509Error::BadSignature)
    }
}

/// Case-insensitive ASCII compare.
fn ascii_eq_ignore_case(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .all(|(x, y)| x.to_ascii_lowercase() == y.to_ascii_lowercase())
}

/// Does `pattern` (a SAN dNSName, possibly `*.example.com`) match
/// `host`? A wildcard matches exactly one left-most label.
pub fn hostname_matches(pattern: &str, host: &str) -> bool {
    if let Some(suffix) = pattern.strip_prefix("*.") {
        if ascii_eq_ignore_case(pattern, host) {
            return true;
        }
        let Some((first, rest)) = host.split_once('.') else {
            return false;
        };
        !first.is_empty() && ascii_eq_ignore_case(rest, suffix)
    } else {
        ascii_eq_ignore_case(pattern, host)
    }
}

/// Check the leaf certificate against `host` (DNS name or IPv4
/// literal "a.b.c.d"). SAN first, CN fallback for DNS names only.
fn check_hostname(cert: &Certificate, host: &str) -> Result<(), X509Error> {
    let ip = parse_ipv4(host);
    match ip {
        Some(addr) => {
            if cert.san_ip.iter().any(|&a| a == addr) {
                Ok(())
            } else {
                Err(X509Error::HostnameMismatch)
            }
        }
        None => {
            for name in &cert.san_dns {
                if hostname_matches(name, host) {
                    return Ok(());
                }
            }
            if !cert.san_dns.is_empty() {
                return Err(X509Error::HostnameMismatch);
            }
            // No SAN: fall back to the most-specific CN.
            if !cert.common_name.is_empty() && hostname_matches(&cert.common_name, host) {
                Ok(())
            } else {
                Err(X509Error::HostnameMismatch)
            }
        }
    }
}

fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let parts: Vec<&str> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut out = [0u8; 4];
    for (i, p) in parts.iter().enumerate() {
        out[i] = p.parse().ok()?;
    }
    Some(out)
}

fn check_validity(cert: &Certificate, now: Option<u64>) -> Result<(), X509Error> {
    let Some(now) = now else {
        // No trustworthy clock: skip the expiry check, loudly.
        crate::println!("[x509] WARNING: no trustworthy time; skipping certificate expiry check");
        return Ok(());
    };
    if now < cert.not_before {
        return Err(X509Error::NotYetValid);
    }
    if now > cert.not_after {
        return Err(X509Error::Expired);
    }
    Ok(())
}

/// Verify a presented chain (leaf first) against the full Mozilla
/// root store (roots.rs, Stage 69). Only a `test-ca` feature build
/// additionally falls back to the TEST-ONLY anchor for local test
/// servers (logged loudly); default and release builds reject any
/// chain that does not terminate at a Mozilla root.
/// Path building: DFS over presented certs (extras/cross-signs
/// tolerated, unparseable certs skipped) terminating at a store
/// root whose key verifies the last signature, respecting root
/// validity, distrust-after (path certs must predate it) and
/// pathLen. Revocation/CT/name-constraints are out of scope —
/// same anchors as Firefox, not full Firefox PKI validation.
pub fn verify_chain(
    chain_der: &[Vec<u8>],
    host: &str,
    now_unix: Option<u64>,
) -> Result<Certificate, X509Error> {
    if chain_der.is_empty() || chain_der.len() > 8 {
        return Err(X509Error::Malformed);
    }
    if chain_der.iter().any(|d| d.len() > 16 * 1024) {
        return Err(X509Error::Malformed);
    }
    // Leaf must parse; extras that fail parse are unusable, not fatal.
    let leaf = parse_certificate(&chain_der[0])?;
    check_hostname(&leaf, host)?;
    check_validity(&leaf, now_unix)?;
    // Stage 76 EKU: a leaf whose extKeyUsage excludes serverAuth
    // (e.g. a clientAuth-only cert presented by a server) is
    // rejected. Absent EKU = unrestricted (RFC 5280). Intermediate
    // EKU constraints are not enforced — documented limit.
    if !leaf.eku_allows(eku::SERVER_AUTH) {
        crate::println!("[x509] leaf EKU does not permit serverAuth — rejecting");
        return Err(X509Error::WrongKeyUsage);
    }
    let mut certs: Vec<Certificate> = alloc::vec![leaf];
    for der in &chain_der[1..] {
        if let Ok(c) = parse_certificate(der) {
            certs.push(c);
        }
    }
    let mut visited: Vec<usize> = alloc::vec![0];
    if build_path(&certs, 0, &mut visited, now_unix, 0) {
        return Ok(certs[0].clone());
    }
    // Local-test fallback: test-ca feature builds only. In every
    // other build (including all release builds) the TEST-ONLY
    // anchor is neither trusted nor compiled in.
    #[cfg(feature = "test-ca")]
    {
        crate::println!("[x509] WARNING: chain does not terminate at a Mozilla root; trying TEST-ONLY anchor");
        let anchor = parse_certificate(crate::tls::test_ca::TEST_CA_DER)?;
        let mut visited: Vec<usize> = alloc::vec![0];
        if build_path_test(&certs, 0, &mut visited, now_unix, &anchor) {
            crate::println!("[x509] WARNING: accepted via TEST-ONLY anchor");
            return Ok(certs[0].clone());
        }
    }
    Err(X509Error::ChainDoesNotTerminateAtAnchor)
}

fn build_path(
    certs: &[Certificate],
    idx: usize,
    visited: &mut Vec<usize>,
    now: Option<u64>,
    ca_below: usize,
) -> bool {
    if visited.len() > 6 {
        return false;
    }
    let cert = &certs[idx];
    // Terminate at a Mozilla root?
    for root in find_roots(&cert.issuer) {
        if let Some(now) = now {
            if now < root.not_before || now > root.not_after {
                continue;
            }
            if root.distrust_after != 0
                && visited.iter().any(|&i| certs[i].not_before > root.distrust_after)
            {
                continue;
            }
        }
        if let Some(pl) = root.path_len {
            if ca_below > pl as usize {
                continue;
            }
        }
        if verify_signature(cert.signature_scheme, &root.key, &cert.tbs, &cert.signature).is_ok() {
            crate::println!("[x509] chain terminates at Mozilla root ({} roots in store)",
                crate::tls::roots::ROOT_COUNT);
            return true;
        }
    }
    // Or via a presented intermediate.
    for (j, cand) in certs.iter().enumerate() {
        if visited.contains(&j) || cand.subject != cert.issuer {
            continue;
        }
        if cand.is_ca != Some(true) {
            continue;
        }
        if check_validity(cand, now).is_err() {
            continue;
        }
        if verify_signature(cert.signature_scheme, &cand.public_key, &cert.tbs, &cert.signature).is_err() {
            continue;
        }
        visited.push(j);
        if build_path(certs, j, visited, now, ca_below + 1) {
            return true;
        }
        visited.pop();
    }
    false
}

#[cfg(feature = "test-ca")]
fn build_path_test(
    certs: &[Certificate],
    idx: usize,
    visited: &mut Vec<usize>,
    now: Option<u64>,
    anchor: &Certificate,
) -> bool {
    if visited.len() > 6 {
        return false;
    }
    let cert = &certs[idx];
    if cert.der == anchor.der {
        return verify_signature(cert.signature_scheme, &cert.public_key, &cert.tbs, &cert.signature).is_ok();
    }
    if cert.issuer == anchor.subject
        && verify_signature(cert.signature_scheme, &anchor.public_key, &cert.tbs, &cert.signature).is_ok()
    {
        return true;
    }
    for (j, cand) in certs.iter().enumerate() {
        if visited.contains(&j) || cand.subject != cert.issuer || cand.is_ca != Some(true) {
            continue;
        }
        if check_validity(cand, now).is_err() {
            continue;
        }
        if verify_signature(cert.signature_scheme, &cand.public_key, &cert.tbs, &cert.signature).is_err() {
            continue;
        }
        visited.push(j);
        if build_path_test(certs, j, visited, now, anchor) {
            return true;
        }
        visited.pop();
    }
    false
}

/// Verify a TLS 1.3 CertificateVerify signature over the transcript
/// hash. `signed_data` is the 64 spaces + context + 0x00 +
/// transcript-hash blob the server signed.
pub fn verify_certificate_verify(
    scheme: SigScheme,
    key: &RsaPublicKey,
    signed_data: &[u8],
    signature: &[u8],
) -> Result<(), X509Error> {
    verify_rsa_signature(scheme, key, signed_data, signature)
}

/// Verify a signature with any supported key type. ECDSA signature
/// is DER SEQUENCE { INTEGER r, INTEGER s } in certificates, and
/// the same encoding in TLS CertificateVerify.
pub fn verify_signature(
    scheme: SigScheme,
    key: &PublicKey,
    data: &[u8],
    signature: &[u8],
) -> Result<(), X509Error> {
    match (scheme, key) {
        (SigScheme::Ecdsa(hash), PublicKey::Ec(curve, point)) => {
            let mut r = Der::new(signature);
            let seq = r.seq()?;
            let mut seq = seq;
            let r_bytes = seq.expect(0x02)?;
            let s_bytes = seq.expect(0x02)?;
            let cl = curve.coord_len();
            if point.len() != 1 + 2 * cl {
                return Err(X509Error::Malformed);
            }
            let digest = hash.hash(data);
            if crate::crypto::ecdsa::verify(
                *curve,
                &point[1..1 + cl],
                &point[1 + cl..],
                &digest,
                r_bytes,
                s_bytes,
            ) {
                Ok(())
            } else {
                Err(X509Error::BadSignature)
            }
        }
        (_, PublicKey::Rsa(k)) => verify_rsa_signature(scheme, k, data, signature),
        _ => Err(X509Error::UnsupportedAlgorithm),
    }
}

/// One Mozilla root-store anchor (LRS1 record, roots.rs).
pub struct RootAnchor {
    pub not_before: u64,
    pub not_after: u64,
    pub distrust_after: u64,
    pub path_len: Option<u8>,
    pub key: PublicKey,
}

/// Find store roots whose subject hash matches `issuer` (Name
/// contents, as stored by the parser). Hash is a lookup index
/// only; signature verification decides trust.
pub fn find_roots(issuer: &[u8]) -> Vec<RootAnchor> {
    let blob = crate::tls::roots::ROOTS_LRS1;
    let mut out = Vec::new();
    if blob.len() < 16 || &blob[0..4] != b"LRS1" {
        return out;
    }
    let want = crate::crypto::sha256::hash(issuer);
    let mut pos = 16usize;
    while pos + 32 <= blob.len() {
        let hash = &blob[pos..pos + 16];
        let nb = u32::from_le_bytes(blob[pos+16..pos+20].try_into().unwrap()) as u64;
        let na = u32::from_le_bytes(blob[pos+20..pos+24].try_into().unwrap()) as u64;
        let da = u32::from_le_bytes(blob[pos+24..pos+28].try_into().unwrap()) as u64;
        let kind = blob[pos + 28];
        let path_len_raw = blob[pos + 29];
        let klen = u16::from_le_bytes(blob[pos+30..pos+32].try_into().unwrap()) as usize;
        let key_bytes = &blob[pos + 32..pos + 32 + klen];
        if hash == &want[..16] {
            let key = match kind {
                1 => PublicKey::Rsa(RsaPublicKey::from_be_bytes(key_bytes, &[0x01, 0x00, 0x01])),
                5 => {
                    let (m, e) = key_bytes.split_at(klen - 4);
                    let exp = u32::from_le_bytes(e.try_into().unwrap());
                    PublicKey::Rsa(RsaPublicKey::from_be_bytes(m, &exp.to_be_bytes()))
                }
                2 => PublicKey::Ec(crate::crypto::ecdsa::Curve::P256, key_bytes.to_vec()),
                3 => PublicKey::Ec(crate::crypto::ecdsa::Curve::P384, key_bytes.to_vec()),
                4 => PublicKey::Ec(crate::crypto::ecdsa::Curve::P521, key_bytes.to_vec()),
                _ => PublicKey::Unsupported,
            };
            out.push(RootAnchor {
                not_before: nb,
                not_after: na,
                distrust_after: da,
                path_len: if path_len_raw == 0xFF { None } else { Some(path_len_raw) },
                key,
            });
        }
        pos += 32 + klen;
    }
    out
}
