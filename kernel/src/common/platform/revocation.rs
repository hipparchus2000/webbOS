//! TLS revocation checking (Stage 75, fetching/EKU/PSS Stage 76):
//! CRL parsing/verification and OCSP response verification
//! (RFC 5280 / RFC 6960), OCSP stapling in the TLS client, and
//! CRL/OCSP fetching over plain HTTP from the leaf's CDP/AIA
//! URIs when no staple is present (revocation endpoints are
//! HTTP by design — the response is signed, TLS would be
//! circular). Fetches send/store no cookies and are size-capped.
//!
//! Policy: hard-fail on a revoked verdict or an invalid STAPLED
//! response; soft-fail (log + continue) when fetching fails or
//! a fetched response does not verify — an attacker who can
//! block the fetch can already force that outcome, so treating
//! it as fatal would only add a denial-of-service. Signature
//! checks go through the X.509 verifier (RSA PKCS#1 and
//! RSASSA-PSS with parsed parameters, ECDSA). Delegated OCSP
//! responders must carry the OCSP-signing EKU and be in their
//! validity window; CertID issuer name/key hashes are checked
//! (SHA-1 or SHA-256), as is the responderID when present.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::crypto::{sha1, sha256};
use crate::println;
use crate::tls::x509::{self, eku, Certificate, SigScheme};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevocationStatus {
    Good,
    Revoked,
    Unknown,
}

// ---- minimal DER reader (bounds-checked, fail-closed) ----

struct Der<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Der<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }
    fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }
    fn peek_tag(&self) -> Option<u8> {
        self.buf.get(self.pos).copied()
    }
    /// (tag, value, full TLV span)
    fn read_tlv(&mut self) -> Result<(u8, &'a [u8], &'a [u8]), &'static str> {
        let start = self.pos;
        if self.buf.len() - self.pos < 2 {
            return Err("der: truncated");
        }
        let tag = self.buf[self.pos];
        self.pos += 1;
        let len_byte = self.buf[self.pos];
        self.pos += 1;
        let len: usize = if len_byte & 0x80 == 0 {
            len_byte as usize
        } else {
            let n = (len_byte & 0x7f) as usize;
            if n == 0 || n > 3 || self.buf.len() - self.pos < n {
                return Err("der: bad length");
            }
            let mut len = 0usize;
            for _ in 0..n {
                len = (len << 8) | self.buf[self.pos] as usize;
                self.pos += 1;
            }
            len
        };
        if self.buf.len() - self.pos < len {
            return Err("der: value past end");
        }
        let value = &self.buf[self.pos..self.pos + len];
        self.pos += len;
        Ok((tag, value, &self.buf[start..self.pos]))
    }
    fn expect(&mut self, tag: u8) -> Result<&'a [u8], &'static str> {
        let (t, v, _) = self.read_tlv()?;
        if t != tag {
            return Err("der: unexpected tag");
        }
        Ok(v)
    }
}

fn bit_string(value: &[u8]) -> Result<&[u8], &'static str> {
    if value.is_empty() || value[0] != 0 {
        return Err("der: bad bit string");
    }
    Ok(&value[1..])
}

/// Signature scheme from an AlgorithmIdentifier value. Delegates
/// to the X.509 parser so RSASSA-PSS parameters (hash, MGF,
/// salt length) are parsed exactly as for certificates
/// (Stage 76: PSS CRL/OCSP signatures verify, not rejected).
fn sig_scheme(alg_value: &[u8]) -> Result<SigScheme, &'static str> {
    x509::parse_sig_scheme(alg_value)
        .map_err(|_| "revocation: unsupported signature algorithm")
}

/// Rebuild the full Name TLV from its stored contents (CertID
/// issuerNameHash covers the DER encoding, tag+length included).
fn name_tlv(contents: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(contents.len() + 4);
    out.push(0x30);
    let n = contents.len();
    if n < 128 {
        out.push(n as u8);
    } else if n < 256 {
        out.push(0x81);
        out.push(n as u8);
    } else {
        out.push(0x82);
        out.push((n >> 8) as u8);
        out.push(n as u8);
    }
    out.extend_from_slice(contents);
    out
}

/// UTCTime (0x17) / GeneralizedTime (0x18) -> unix seconds.
fn parse_time(tag: u8, v: &[u8]) -> Result<u64, &'static str> {
    let s = core::str::from_utf8(v).map_err(|_| "time: not ascii")?;
    let digits = |a: usize, b: usize| -> Result<u64, &'static str> {
        s.get(a..b)
            .ok_or("time: short")?
            .parse::<u64>()
            .map_err(|_| "time: not digits")
    };
    let (year, rest) = if tag == 0x17 {
        let yy = digits(0, 2)?;
        (if yy >= 50 { 1900 + yy } else { 2000 + yy }, 2usize)
    } else if tag == 0x18 {
        (digits(0, 4)?, 4usize)
    } else {
        return Err("time: unexpected tag");
    };
    let month = digits(rest, rest + 2)?;
    let day = digits(rest + 2, rest + 4)?;
    let hour = digits(rest + 4, rest + 6)?;
    let min = digits(rest + 6, rest + 8)?;
    let sec = digits(rest + 8, rest + 10).unwrap_or(0);
    if !(1..=12).contains(&month) || day == 0 || day > 31 {
        return Err("time: out of range");
    }
    // Days since epoch (Howard Hinnant's civil algorithm).
    let y = if month <= 2 { year - 1 } else { year } as i64;
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe as i64 - 719468;
    if days < 0 {
        return Err("time: before epoch");
    }
    Ok(days as u64 * 86400 + hour * 3600 + min * 60 + sec)
}

fn serial_eq(a: &[u8], b: &[u8]) -> bool {
    fn strip<'x>(mut s: &'x [u8]) -> &'x [u8] {
        while s.len() > 1 && s[0] == 0 {
            s = &s[1..];
        }
        s
    }
    strip(a) == strip(b)
}

// ---- CRL ----

#[derive(Debug)]
pub struct Crl {
    pub issuer: Vec<u8>,
    pub this_update: u64,
    pub next_update: Option<u64>,
    pub revoked_serials: Vec<Vec<u8>>,
}

/// Parse + verify a DER CRL against the issuer certificate.
/// Signature and issuer-name match are both required.
pub fn verify_crl(der: &[u8], issuer: &Certificate) -> Result<Crl, &'static str> {
    let mut top = Der::new(der);
    let cert_list = top.expect(0x30)?;
    if !top.is_empty() {
        return Err("crl: trailing data");
    }
    let mut r = Der::new(cert_list);
    let (tag, tbs_value, tbs_full) = r.read_tlv()?;
    if tag != 0x30 {
        return Err("crl: tbs not a sequence");
    }
    let alg_value = r.expect(0x30)?;
    let scheme = sig_scheme(alg_value)?;
    let signature = bit_string(r.expect(0x03)?)?.to_vec();
    x509::verify_signature(scheme, &issuer.public_key, tbs_full, &signature)
        .map_err(|_| "crl: signature verification failed")?;

    let mut tbs = Der::new(tbs_value);
    if tbs.peek_tag() == Some(0x02) {
        let _ = tbs.read_tlv()?; // version (optional)
    }
    let _ = tbs.expect(0x30)?; // signature alg (inside tbs)
    let issuer_name = tbs.expect(0x30)?.to_vec();
    if issuer_name != issuer.subject {
        return Err("crl: issuer does not match CA subject");
    }
    let (tt, tv, _) = tbs.read_tlv()?;
    let this_update = parse_time(tt, tv)?;
    let mut next_update = None;
    let mut revoked_serials = Vec::new();
    // Optional nextUpdate (time), optional revokedCertificates
    // (SEQUENCE OF), optional extensions [0].
    while !tbs.is_empty() {
        let (tag, value, _) = tbs.read_tlv()?;
        match tag {
            0x17 | 0x18 => next_update = Some(parse_time(tag, value)?),
            0x30 => {
                let mut entries = Der::new(value);
                while !entries.is_empty() {
                    let entry = entries.expect(0x30)?;
                    let mut e = Der::new(entry);
                    let serial = e.expect(0x02)?.to_vec();
                    revoked_serials.push(serial);
                    if revoked_serials.len() > 100_000 {
                        return Err("crl: too many entries");
                    }
                }
            }
            _ => {} // extensions etc: ignored
        }
    }
    Ok(Crl {
        issuer: issuer_name,
        this_update,
        next_update,
        revoked_serials,
    })
}

pub fn crl_status(crl: &Crl, serial: &[u8], now: Option<u64>) -> Result<RevocationStatus, &'static str> {
    if let (Some(now), Some(next)) = (now, crl.next_update) {
        if now > next {
            return Err("crl: stale (past nextUpdate)");
        }
    }
    if crl.revoked_serials.iter().any(|s| serial_eq(s, serial)) {
        Ok(RevocationStatus::Revoked)
    } else {
        Ok(RevocationStatus::Good)
    }
}

// ---- OCSP ----

#[derive(Debug)]
pub struct OcspVerdict {
    pub status: RevocationStatus,
    pub this_update: u64,
    pub next_update: Option<u64>,
}

/// Verify a DER OCSP response (as stapled: the full
/// OCSPResponse) for `leaf` issued by `issuer`.
/// The response signature must verify under the issuer key or
/// under an embedded delegated responder certificate: signed by
/// the issuer, carrying the OCSP-signing EKU explicitly, and in
/// its validity window (Stage 76). CertID issuer hashes and the
/// responderID are checked against the issuer/signer.
pub fn verify_ocsp_response(
    der: &[u8],
    leaf: &Certificate,
    issuer: &Certificate,
    now: Option<u64>,
) -> Result<OcspVerdict, &'static str> {
    let mut top = Der::new(der);
    let resp_value = top.expect(0x30)?;
    let mut resp = Der::new(resp_value);
    let status_enum = resp.expect(0x0A)?;
    if status_enum != [0] {
        return Err("ocsp: responder returned an error status");
    }
    let explicit = resp.expect(0xA0)?;
    let mut rb_outer = Der::new(explicit);
    let rb = rb_outer.expect(0x30)?;
    let mut rb_r = Der::new(rb);
    let oid = rb_r.expect(0x06)?;
    // id-pkix-ocsp-basic 1.3.6.1.5.5.7.48.1.1
    if oid != [0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x30, 0x01, 0x01] {
        return Err("ocsp: not a basic response");
    }
    let basic_bytes = rb_r.expect(0x04)?;
    let mut basic_top = Der::new(basic_bytes);
    let basic = basic_top.expect(0x30)?;
    let mut b = Der::new(basic);
    let (tag, tbs_value, tbs_full) = b.read_tlv()?;
    if tag != 0x30 {
        return Err("ocsp: tbs not a sequence");
    }
    let alg_value = b.expect(0x30)?;
    let scheme = sig_scheme(alg_value)?;
    let signature = bit_string(b.expect(0x03)?)?.to_vec();

    // Optional embedded responder certs [0] EXPLICIT SEQUENCE OF
    // Certificate: the [0] wraps a SEQUENCE, which wraps the
    // certs (openssl encodes it that way; some responders put
    // certs directly under [0] — accept both, bounded).
    let mut responder_certs: Vec<Certificate> = Vec::new();
    if b.peek_tag() == Some(0xA0) {
        let (_, certs_value, _) = b.read_tlv()?;
        let mut certs = Der::new(certs_value);
        while !certs.is_empty() && responder_certs.len() < 8 {
            let (tag, value, full) = certs.read_tlv()?;
            if let Ok(cert) = x509::parse_certificate(full) {
                responder_certs.push(cert);
            } else if tag == 0x30 {
                let mut inner = Der::new(value);
                while !inner.is_empty() && responder_certs.len() < 8 {
                    let (_, _, inner_full) = inner.read_tlv()?;
                    if let Ok(cert) = x509::parse_certificate(inner_full) {
                        responder_certs.push(cert);
                    }
                }
            }
        }
    }

    // Signature: issuer key, or a delegated responder cert.
    // Delegation rules (RFC 6960 §4.2.2.2): issued by the CA,
    // OCSP-signing EKU present explicitly (absence or a different
    // purpose such as serverAuth is NOT delegation), not itself
    // a CA, and within its validity window when we have a clock.
    let mut signer_subject: Option<Vec<u8>> = None;
    let mut signer_spki: Option<Vec<u8>> = None;
    if x509::verify_signature(scheme, &issuer.public_key, tbs_full, &signature).is_ok() {
        signer_subject = Some(issuer.subject.clone());
        signer_spki = Some(issuer.spki_bits.clone());
    } else {
        for cert in &responder_certs {
            let in_window = match now {
                Some(now) => now >= cert.not_before && now <= cert.not_after,
                None => true,
            };
            println!(
                "[revocation] responder cert: issuer_match={} is_ca={:?} eku_ocsp={} in_window={} ({}..{}, now {:?}) ca_sig={} resp_sig={}",
                cert.issuer == issuer.subject,
                cert.is_ca,
                cert.eku_has(eku::OCSP_SIGNING),
                in_window,
                cert.not_before,
                cert.not_after,
                now,
                x509::verify_signature(
                    cert.signature_scheme,
                    &issuer.public_key,
                    &cert.tbs,
                    &cert.signature,
                )
                .is_ok(),
                x509::verify_signature(scheme, &cert.public_key, tbs_full, &signature).is_ok()
            );
            if cert.issuer == issuer.subject
                && cert.is_ca != Some(true)
                && cert.eku_has(eku::OCSP_SIGNING)
                && in_window
                && x509::verify_signature(
                    cert.signature_scheme,
                    &issuer.public_key,
                    &cert.tbs,
                    &cert.signature,
                )
                .is_ok()
                && x509::verify_signature(scheme, &cert.public_key, tbs_full, &signature).is_ok()
            {
                signer_subject = Some(cert.subject.clone());
                signer_spki = Some(cert.spki_bits.clone());
                break;
            }
        }
    }
    let (Some(signer_subject), Some(signer_spki)) = (signer_subject, signer_spki) else {
        return Err("ocsp: signature verification failed (or responder lacks OCSP-signing EKU)");
    };

    // ResponseData: version [0]?, responderID, producedAt,
    // responses SEQUENCE OF SingleResponse, extensions [1]?
    let mut tbs = Der::new(tbs_value);
    if tbs.peek_tag() == Some(0xA0) {
        let _ = tbs.read_tlv()?;
    }
    // responderID: [1] byName (Name contents) or [2] byKey
    // (SHA-1 of the signer's public key). Must name the signer
    // whose key verified above.
    let (rid_tag, rid_value, _) = tbs.read_tlv()?;
    match rid_tag {
        0xA1 => {
            // EXPLICIT: contents are the Name SEQUENCE TLV.
            let mut inner = Der::new(rid_value);
            let name_contents = inner.expect(0x30)?;
            if name_contents != signer_subject.as_slice() {
                return Err("ocsp: responderID byName does not match signer");
            }
        }
        0x82 => {
            if rid_value != sha1::hash(&signer_spki).as_slice() {
                return Err("ocsp: responderID byKey does not match signer");
            }
        }
        _ => return Err("ocsp: unknown responderID tag"),
    }
    let _ = tbs.expect(0x18)?; // producedAt GeneralizedTime
    let responses = tbs.expect(0x30)?;
    let mut singles = Der::new(responses);
    while !singles.is_empty() {
        let single = singles.expect(0x30)?;
        let mut s = Der::new(single);
        let cert_id = s.expect(0x30)?;
        let mut cid = Der::new(cert_id);
        let hash_alg = cid.expect(0x30)?;
        let issuer_name_hash = cid.expect(0x04)?;
        let issuer_key_hash = cid.expect(0x04)?;
        let serial = cid.expect(0x02)?;
        // CertID must be about THIS issuer (Stage 76): hash
        // algorithm SHA-1 (RFC 6960 default) or SHA-256; name
        // hash over the issuer Name TLV, key hash over the
        // issuer subjectPublicKey contents.
        let mut alg_r = Der::new(hash_alg);
        let hash_oid = alg_r.expect(0x06)?;
        const SHA1_OID: &[u8] = &[0x2b, 0x0e, 0x03, 0x02, 0x1a];
        const SHA256_OID: &[u8] = &[0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
        let (want_name, want_key): (Vec<u8>, Vec<u8>) = if hash_oid == SHA1_OID {
            (
                sha1::hash(&name_tlv(&issuer.subject)).to_vec(),
                sha1::hash(&issuer.spki_bits).to_vec(),
            )
        } else if hash_oid == SHA256_OID {
            (
                sha256::hash(&name_tlv(&issuer.subject)).to_vec(),
                sha256::hash(&issuer.spki_bits).to_vec(),
            )
        } else {
            return Err("ocsp: unsupported CertID hash algorithm");
        };
        if issuer_name_hash != want_name.as_slice()
            || issuer_key_hash != want_key.as_slice()
        {
            return Err("ocsp: CertID issuer hash mismatch");
        }
        if !serial_eq(serial, &leaf.serial) {
            continue; // response for a different certificate
        }
        let (status_tag, _status_value, _) = s.read_tlv()?;
        let status = match status_tag {
            0x80 => RevocationStatus::Good,    // [0] IMPLICIT NULL
            0xA1 => RevocationStatus::Revoked, // [1] IMPLICIT RevokedInfo
            0x82 => RevocationStatus::Unknown, // [2] IMPLICIT UnknownInfo
            _ => return Err("ocsp: unknown certStatus tag"),
        };
        let (tt, tv, _) = s.read_tlv()?;
        let this_update = parse_time(tt, tv)?;
        let mut next_update = None;
        if s.peek_tag() == Some(0xA0) {
            let (_, v, _) = s.read_tlv()?;
            let mut inner = Der::new(v);
            let (nt, nv, _) = inner.read_tlv()?;
            next_update = Some(parse_time(nt, nv)?);
        }
        if let Some(now) = now {
            // Freshness: not from the future (1h skew), not past
            // nextUpdate; without nextUpdate, cap age at 7 days.
            if this_update > now + 3600 {
                return Err("ocsp: thisUpdate in the future");
            }
            match next_update {
                Some(next) if now > next => return Err("ocsp: stale (past nextUpdate)"),
                None if now > this_update + 7 * 86400 => {
                    return Err("ocsp: stale (no nextUpdate, older than 7 days)")
                }
                _ => {}
            }
        }
        return Ok(OcspVerdict {
            status,
            this_update,
            next_update,
        });
    }
    Err("ocsp: no response for this certificate serial")
}


// ---- fetching (Stage 76) ----

const CRL_MAX_BYTES: usize = 4 * 1024 * 1024;
const OCSP_MAX_BYTES: usize = 256 * 1024;

fn der_len(out: &mut Vec<u8>, n: usize) {
    if n < 128 {
        out.push(n as u8);
    } else if n < 256 {
        out.push(0x81);
        out.push(n as u8);
    } else {
        out.push(0x82);
        out.push((n >> 8) as u8);
        out.push(n as u8);
    }
}

fn der_tlv(tag: u8, value: &[u8]) -> Vec<u8> {
    let mut out = alloc::vec![tag];
    der_len(&mut out, value.len());
    out.extend_from_slice(value);
    out
}

/// Build a DER OCSPRequest for `leaf`/`issuer` (single request,
/// SHA-1 CertID, no nonce/extensions — responders that require
/// a nonce are rare and a nonce we cannot check freshness of
/// beyond thisUpdate would add nothing here).
pub fn build_ocsp_request(leaf: &Certificate, issuer: &Certificate) -> Vec<u8> {
    // CertID ::= SEQUENCE { hashAlgorithm, issuerNameHash,
    // issuerKeyHash, serialNumber }
    let mut cert_id = Vec::new();
    let mut alg = Vec::new();
    alg.extend_from_slice(&der_tlv(0x06, &[0x2b, 0x0e, 0x03, 0x02, 0x1a])); // SHA-1
    alg.extend_from_slice(&[0x05, 0x00]); // NULL params
    cert_id.extend_from_slice(&der_tlv(0x30, &alg));
    cert_id.extend_from_slice(&der_tlv(
        0x04,
        &sha1::hash(&name_tlv(&issuer.subject)),
    ));
    cert_id.extend_from_slice(&der_tlv(0x04, &sha1::hash(&issuer.spki_bits)));
    // Serial as DER INTEGER (leaf.serial is the INTEGER contents
    // from the certificate, already minimal two's-complement).
    cert_id.extend_from_slice(&der_tlv(0x02, &leaf.serial));
    let request = der_tlv(0x30, &der_tlv(0x30, &cert_id));
    let request_list = der_tlv(0x30, &request);
    let tbs = der_tlv(0x30, &request_list);
    der_tlv(0x30, &tbs)
}

/// HTTP fetch with revocation rules: http:// only (an https://
/// revocation URI would need the very TLS stack being checked —
/// refused loudly, not silently upgraded), no cookies, bounded
/// body, 200 only.
fn http_fetch(
    url: &str,
    post_body: Option<(&str, Vec<u8>)>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if !url.starts_with("http://") {
        return Err(format!("revocation fetch: refusing non-http URI {}", url));
    }
    // Bring the network up if nothing has yet (the TLS path has
    // usually done this; the `revoke` shell command has not).
    // Same policy as fetch_url: DHCP, else QEMU user-net static.
    if !crate::net::get_config().is_configured() {
        println!("[revocation] no IP configured, trying DHCP...");
        if !crate::net::dhcp::start_dhcp() {
            println!("[revocation] DHCP failed, static 10.0.2.15 config");
            crate::net::set_config(crate::net::NetworkConfig {
                ip: crate::net::Ipv4Address::from_octets(10, 0, 2, 15),
                netmask: crate::net::Ipv4Address::from_octets(255, 255, 255, 0),
                gateway: crate::net::Ipv4Address::from_octets(10, 0, 2, 2),
                dns: crate::net::Ipv4Address::from_octets(8, 8, 8, 8),
                dns2: crate::net::Ipv4Address::unspecified(),
            });
        }
    }
    let mut req = match post_body {
        Some((content_type, body)) => {
            let mut r = crate::net::http::Request::post(url, body)
                .map_err(|e| format!("bad URI {}: {:?}", url, e))?;
            r.header("Content-Type", content_type);
            r
        }
        None => crate::net::http::Request::get(url)
            .map_err(|e| format!("bad URI {}: {:?}", url, e))?,
    };
    req.no_cookies = true;
    req.top_level = false;
    req.header("Accept", "application/ocsp-response, application/pkix-crl, */*");
    let client = crate::net::http::Client::new();
    let resp = client
        .request(&req)
        .map_err(|e| format!("fetch {} failed: {:?}", url, e))?;
    if resp.status != 200 {
        return Err(format!("fetch {} -> HTTP {}", url, resp.status));
    }
    if resp.body.len() > max_bytes {
        return Err(format!(
            "fetch {} -> {} bytes over the {}-byte cap",
            url,
            resp.body.len(),
            max_bytes
        ));
    }
    Ok(resp.body)
}

/// Fetch a CRL from a CDP URI (DER expected; PEM is rejected by
/// the verifier's DER parser, loudly).
pub fn fetch_crl(url: &str) -> Result<Vec<u8>, String> {
    http_fetch(url, None, CRL_MAX_BYTES)
}

/// Fetch an OCSP response from an AIA URI (POST request; some
/// responders also accept GET with the request base64'd in the
/// path — POST is the interoperable form).
pub fn fetch_ocsp(url: &str, leaf: &Certificate, issuer: &Certificate) -> Result<Vec<u8>, String> {
    let body = build_ocsp_request(leaf, issuer);
    http_fetch(url, Some(("application/ocsp-request", body)), OCSP_MAX_BYTES)
}

/// Fetched-revocation check for a leaf with no OCSP staple:
/// try the first AIA OCSP URI, then the first CDP CRL URI.
/// Returns Good/Revoked on a verified response, Unknown when
/// nothing could be fetched/verified (soft-fail; caller logs).
/// Bounded to one OCSP + one CRL attempt so a hanging responder
/// cannot stall the handshake through a long URI list.
pub fn check_fetched(
    leaf: &Certificate,
    issuer: &Certificate,
    now: Option<u64>,
) -> RevocationStatus {
    if let Some(url) = leaf.ocsp_urls.first() {
        match fetch_ocsp(url, leaf, issuer) {
            Ok(der) => match verify_ocsp_response(&der, leaf, issuer, now) {
                Ok(verdict) => {
                    println!("[revocation] fetched OCSP {} -> {:?}", url, verdict.status);
                    return verdict.status;
                }
                Err(e) => println!("[revocation] fetched OCSP {} invalid: {} (soft-fail)", url, e),
            },
            Err(e) => println!("[revocation] OCSP fetch soft-fail: {}", e),
        }
    }
    if let Some(url) = leaf.crl_urls.first() {
        match fetch_crl(url) {
            Ok(der) => match verify_crl(&der, issuer) {
                Ok(crl) => match crl_status(&crl, &leaf.serial, now) {
                    Ok(status) => {
                        println!("[revocation] fetched CRL {} -> {:?}", url, status);
                        return status;
                    }
                    Err(e) => println!("[revocation] fetched CRL {} unusable: {} (soft-fail)", url, e),
                },
                Err(e) => println!("[revocation] fetched CRL {} invalid: {} (soft-fail)", url, e),
            },
            Err(e) => println!("[revocation] CRL fetch soft-fail: {}", e),
        }
    }
    RevocationStatus::Unknown
}

fn hex_decode(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 2);
    let mut i = 0;
    while i + 1 < bytes.len() {
        let v = u8::from_str_radix(core::str::from_utf8(&bytes[i..i + 2]).unwrap_or("00"), 16)
            .unwrap_or(0);
        out.push(v);
        i += 2;
    }
    out
}

pub fn selftest() -> (u32, u32) {
    use super::fixtures;
    let mut pass = 0;
    let mut fail = 0;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[platformtest] PASS {}", name);
        } else {
            fail += 1;
            println!("[platformtest] FAIL {}", name);
        }
    };
    let ca = x509::parse_certificate(&hex_decode(fixtures::CA_DER_HEX));
    let good = x509::parse_certificate(&hex_decode(fixtures::GOOD_DER_HEX));
    let revoked = x509::parse_certificate(&hex_decode(fixtures::REVOKED_DER_HEX));
    let (Ok(ca), Ok(good), Ok(revoked)) = (ca, good, revoked) else {
        check("revocation fixtures parse", false);
        return (pass, fail);
    };
    check("revocation fixtures parse", true);
    let now = Some(fixtures::FIXTURE_NOW);

    match verify_crl(&hex_decode(fixtures::CRL_DER_HEX), &ca) {
        Ok(crl) => {
            check(
                "crl revoked serial",
                crl_status(&crl, &revoked.serial, now) == Ok(RevocationStatus::Revoked),
            );
            check(
                "crl good serial",
                crl_status(&crl, &good.serial, now) == Ok(RevocationStatus::Good),
            );
        }
        Err(e) => {
            println!("[platformtest] crl error: {}", e);
            check("crl revoked serial", false);
            check("crl good serial", false);
        }
    }
    // Tampered CRL must fail signature verification.
    let mut bad_crl = hex_decode(fixtures::CRL_DER_HEX);
    let n = bad_crl.len();
    bad_crl[n - 10] ^= 0xFF;
    check("crl tamper rejected", verify_crl(&bad_crl, &ca).is_err());

    check(
        "ocsp revoked",
        verify_ocsp_response(&hex_decode(fixtures::OCSP_REVOKED_HEX), &revoked, &ca, now)
            .map(|v| v.status)
            == Ok(RevocationStatus::Revoked),
    );
    check(
        "ocsp good",
        verify_ocsp_response(&hex_decode(fixtures::OCSP_GOOD_HEX), &good, &ca, now)
            .map(|v| v.status)
            == Ok(RevocationStatus::Good),
    );
    let mut bad_ocsp = hex_decode(fixtures::OCSP_GOOD_HEX);
    // Flip a signature byte (the tail is the embedded responder
    // cert, which the issuer-key path correctly ignores).
    bad_ocsp[300] ^= 0xFF;
    check(
        "ocsp tamper rejected",
        verify_ocsp_response(&bad_ocsp, &good, &ca, now).is_err(),
    );
    // Stale check: fixture response at +30 days is rejected.
    check(
        "ocsp stale rejected",
        verify_ocsp_response(
            &hex_decode(fixtures::OCSP_GOOD_HEX),
            &good,
            &ca,
            Some(fixtures::FIXTURE_NOW + 30 * 86400),
        )
        .is_err(),
    );

    // ---- Stage 76 fixtures: PSS, EKU, AIA/CDP parsing ----
    let ca76 = x509::parse_certificate(&hex_decode(super::fixtures76::CA76_DER_HEX));
    let good76 = x509::parse_certificate(&hex_decode(super::fixtures76::GOOD76_DER_HEX));
    let revoked76 =
        x509::parse_certificate(&hex_decode(super::fixtures76::REVOKED76_DER_HEX));
    let client76 = x509::parse_certificate(&hex_decode(super::fixtures76::CLIENT76_DER_HEX));
    match (ca76, good76, revoked76, client76) {
        (Ok(ca76), Ok(good76), Ok(revoked76), Ok(client76)) => {
            let now76 = Some(super::fixtures76::FIXTURE76_NOW);
            check(
                "aia/cdp uri parse",
                good76.ocsp_urls == alloc::vec![alloc::string::String::from(
                    "http://10.0.2.2:18080/ocsp"
                )] && good76.crl_urls
                    == alloc::vec![alloc::string::String::from(
                        "http://10.0.2.2:18080/ca.crl"
                    )],
            );
            check(
                "eku serverAuth allowed, clientAuth-only rejected",
                good76.eku_allows(eku::SERVER_AUTH)
                    && !client76.eku_allows(eku::SERVER_AUTH)
                    && client76.eku_allows(eku::CLIENT_AUTH),
            );
            // PSS-signed CRL verifies and revokes 0x1001 only.
            match verify_crl(&hex_decode(super::fixtures76::CRL_PSS76_DER_HEX), &ca76) {
                Ok(crl) => {
                    check(
                        "crl pss signature + revoked serial",
                        crl_status(&crl, &revoked76.serial, now76)
                            == Ok(RevocationStatus::Revoked)
                            && crl_status(&crl, &good76.serial, now76)
                                == Ok(RevocationStatus::Good),
                    );
                }
                Err(e) => {
                    println!("[platformtest] crl-pss error: {}", e);
                    check("crl pss signature + revoked serial", false);
                }
            }
            match verify_ocsp_response(
                &hex_decode(super::fixtures76::OCSP_DELEGATED76_DER_HEX),
                &good76,
                &ca76,
                now76,
            ) {
                Ok(v) => check(
                    "ocsp delegated responder (EKU ok)",
                    v.status == RevocationStatus::Good,
                ),
                Err(e) => {
                    println!("[platformtest] ocsp-delegated error: {}", e);
                    check("ocsp delegated responder (EKU ok)", false);
                }
            }
            check(
                "ocsp responder without OCSP-signing EKU rejected",
                verify_ocsp_response(
                    &hex_decode(super::fixtures76::OCSP_BADEKU76_DER_HEX),
                    &good76,
                    &ca76,
                    now76,
                )
                .is_err(),
            );
            check(
                "ocsp pss signature",
                verify_ocsp_response(
                    &hex_decode(super::fixtures76::OCSP_PSS76_DER_HEX),
                    &good76,
                    &ca76,
                    now76,
                )
                .map(|v| v.status)
                    == Ok(RevocationStatus::Good),
            );
            // OCSP request builder: DER shape + CertID hashes
            // round-trip through our own parser expectations
            // (openssl validates it live in the fetch test).
            let req = build_ocsp_request(&good76, &ca76);
            check(
                "ocsp request build",
                req.len() > 40
                    && req[0] == 0x30
                    && req.windows(20).any(|w| {
                        w == sha1::hash(&name_tlv(&ca76.subject)).as_slice()
                    }),
            );
            check("sha1 vectors", sha1::selftest());
        }
        _ => {
            check("stage76 fixtures parse", false);
        }
    }
    (pass, fail)
}
