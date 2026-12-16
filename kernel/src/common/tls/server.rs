//! TLS 1.3 server (RFC 8446), the mirror of the client in
//! `super`: single cipher suite TLS_CHACHA20_POLY1305_SHA256
//! (0x1303), X25519 key exchange, ECDSA P-256 server certificate
//! (self-signed, generated in-tree — see `identity_from_private_key`).
//!
//! Built for the VNC VeNCrypt server (bundle2::vnc), so it is
//! poll-driven and non-blocking: the caller feeds raw TCP bytes
//! and gets back wire bytes to send plus decrypted application
//! plaintext. No TLS 1.2, no client certificates, no PSK /
//! resumption / early data, no HelloRetryRequest (a ClientHello
//! without an X25519 key share is refused with an alert; every
//! current viewer — TigerVNC/GnuTLS, OpenSSL — offers one), no
//! AES-GCM suites (the in-tree AES has no GCM mode).
//!
//! The certificate is self-signed: trust comes from the user
//! verifying the SHA-256 fingerprint the OS prints against the
//! one the viewer shows, exactly like an SSH host key. The cert
//! is regenerated deterministically from the stored private key
//! (RFC 6979 signing, fixed name/validity, serial derived from
//! the public key), so the fingerprint is stable across reboots
//! until the user explicitly regenerates the key.

use alloc::string::String;
use alloc::vec::Vec;

use super::{record_header, u24_len, ContentType, TlsError, MAX_RECORD_LEN};
use crate::crypto::chacha20::{ChaCha20Poly1305, KEY_SIZE as CHACHA_KEY_SIZE, NONCE_SIZE};
use crate::crypto::{ecdsa, hkdf, rng, sha256, x25519};
use crate::println;

// ============================ certificate ============================

/// A server identity: DER certificate + P-256 private scalar.
pub struct ServerIdentity {
    pub cert_der: Vec<u8>,
    pub private_key: [u8; 32],
    /// Base64 SHA-256 of the SubjectPublicKeyInfo — the
    /// `pin-sha256="..."` value TigerVNC's certificate prompt
    /// actually shows (verified against Viewer 1.13.1; it does
    /// not show the certificate fingerprint). The OS prints
    /// this so the user can compare like with like.
    pub spki_pin: String,
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let b = [
            chunk[0] as u32,
            *chunk.get(1).unwrap_or(&0) as u32,
            *chunk.get(2).unwrap_or(&0) as u32,
        ];
        let n = (b[0] << 16) | (b[1] << 8) | b[2];
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

fn der_len(out: &mut Vec<u8>, len: usize) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len < 0x100 {
        out.push(0x81);
        out.push(len as u8);
    } else {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push(len as u8);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(content.len() + 4);
    out.push(tag);
    der_len(&mut out, content.len());
    out.extend_from_slice(content);
    out
}

fn der_seq(parts: &[Vec<u8>]) -> Vec<u8> {
    let mut content = Vec::new();
    for part in parts {
        content.extend_from_slice(part);
    }
    der_tlv(0x30, &content)
}

/// DER INTEGER from big-endian magnitude bytes (adds the sign pad).
fn der_int(magnitude: &[u8]) -> Vec<u8> {
    let mut content = Vec::new();
    let first_nonzero = magnitude.iter().position(|&b| b != 0).unwrap_or(magnitude.len() - 1);
    let trimmed = &magnitude[first_nonzero..];
    if trimmed[0] & 0x80 != 0 {
        content.push(0);
    }
    content.extend_from_slice(trimmed);
    der_tlv(0x02, &content)
}

/// OID from its pre-encoded content bytes.
fn der_oid(content: &[u8]) -> Vec<u8> {
    der_tlv(0x06, content)
}

// OID content bytes:
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x02, 0x01]; // 1.2.840.10045.2.1
const OID_PRIME256V1: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x03, 0x01, 0x07]; // 1.2.840.10045.3.1.7
const OID_ECDSA_SHA256: &[u8] = &[0x2A, 0x86, 0x48, 0xCE, 0x3D, 0x04, 0x03, 0x02]; // 1.2.840.10045.4.3.2
const OID_CN: &[u8] = &[0x55, 0x04, 0x03]; // 2.5.4.3
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1D, 0x13]; // 2.5.29.19
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x0F]; // 2.5.29.15
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1D, 0x25]; // 2.5.29.37
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1D, 0x11]; // 2.5.29.17
const OID_SERVER_AUTH: &[u8] = &[0x2B, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]; // 1.3.6.1.5.5.7.3.1

fn der_name(cn: &str) -> Vec<u8> {
    // Name ::= RDNSequence ::= SEQUENCE OF SET OF SEQUENCE { OID, UTF8String }
    let atv = der_seq(&[der_oid(OID_CN), der_tlv(0x0C, cn.as_bytes())]);
    let rdn = der_tlv(0x31, &atv);
    der_tlv(0x30, &rdn)
}

fn der_extension(oid: &[u8], critical: bool, value_der: &[u8]) -> Vec<u8> {
    let mut parts = alloc::vec![der_oid(oid)];
    if critical {
        parts.push(der_tlv(0x01, &[0xFF])); // BOOLEAN TRUE
    }
    parts.push(der_tlv(0x04, value_der)); // OCTET STRING wrapping the value
    der_seq(&parts)
}

/// Build the self-signed certificate for a private key.
/// Deterministic: same key in, same DER out.
pub fn identity_from_private_key(private_key: &[u8; 32]) -> Option<ServerIdentity> {
    let (qx, qy) = ecdsa::public_from_private_p256(private_key)?;

    // Serial: first 16 bytes of SHA-256(public point), top bit
    // cleared so it is a positive INTEGER without a pad byte.
    let mut point = alloc::vec![0x04u8];
    point.extend_from_slice(&qx);
    point.extend_from_slice(&qy);
    let mut serial = sha256::hash(&point)[..16].to_vec();
    serial[0] &= 0x7F;
    if serial.iter().all(|&b| b == 0) {
        serial[15] = 1;
    }

    let alg_id = der_seq(&[der_oid(OID_ECDSA_SHA256)]);
    let name = der_name("lenaos");
    // Wide validity: trust is the fingerprint, not the dates, and
    // a wrong RTC should not brick remote access. UTCTime range.
    let validity = der_seq(&[
        der_tlv(0x17, b"200101000000Z"),
        der_tlv(0x17, b"491231235959Z"),
    ]);
    let spki = der_seq(&[
        der_seq(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]),
        der_tlv(0x03, &[&[0x00u8][..], &point[..]].concat()),
    ]);
    let extensions = der_seq(&[
        // basicConstraints CA:FALSE (empty SEQUENCE), critical.
        der_extension(OID_BASIC_CONSTRAINTS, true, &der_seq(&[])),
        // keyUsage digitalSignature only, critical.
        der_extension(OID_KEY_USAGE, true, &der_tlv(0x03, &[0x07, 0x80])),
        // extKeyUsage serverAuth.
        der_extension(
            OID_EXT_KEY_USAGE,
            false,
            &der_seq(&[der_oid(OID_SERVER_AUTH)]),
        ),
        // subjectAltName dNSName:lenaos.
        der_extension(
            OID_SUBJECT_ALT_NAME,
            false,
            &der_seq(&[der_tlv(0x82, b"lenaos")]),
        ),
    ]);

    let spki_pin = base64(&sha256::hash(&spki));

    let tbs = der_seq(&[
        der_tlv(0xA0, &der_int(&[2])), // [0] version v3
        der_int(&serial),
        alg_id.clone(),
        name.clone(), // issuer
        validity,
        name, // subject
        spki,
        der_tlv(0xA3, &extensions), // [3] extensions
    ]);

    let digest = sha256::hash(&tbs);
    let (r, s) = ecdsa::sign_p256(private_key, &digest)?;
    let signature = der_seq(&[der_int(&r), der_int(&s)]);
    let cert_der = der_seq(&[
        tbs,
        alg_id,
        der_tlv(0x03, &[&[0x00u8][..], &signature[..]].concat()),
    ]);

    Some(ServerIdentity {
        cert_der,
        private_key: *private_key,
        spki_pin,
    })
}

/// Generate a fresh identity (new keypair + certificate).
pub fn generate_identity() -> ServerIdentity {
    let (private_key, _qx, _qy) = ecdsa::generate_keypair_p256();
    identity_from_private_key(&private_key).expect("fresh keypair is valid")
}

/// SHA-256 fingerprint of a certificate, colon-separated hex —
/// the form viewers display for verification.
pub fn fingerprint(cert_der: &[u8]) -> String {
    let hash = sha256::hash(cert_der);
    let mut out = String::with_capacity(32 * 3);
    for (i, byte) in hash.iter().enumerate() {
        if i > 0 {
            out.push(':');
        }
        out.push_str(&alloc::format!("{:02X}", byte));
    }
    out
}

// ============================ server session ============================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for the ClientHello handshake message.
    ClientHello,
    /// Server flight sent, waiting for the client Finished.
    ClientFinished,
    /// Handshake complete; application data flows.
    Established,
    Closed,
}

/// One TLS 1.3 server connection. Feed raw TCP bytes with
/// `feed`, send back whatever wire bytes it returns, and take
/// decrypted application plaintext from the same call.
pub struct TlsServerSession {
    identity_cert: Vec<u8>,
    identity_key: [u8; 32],
    phase: Phase,
    /// Raw record bytes not yet consumed.
    rx_buf: Vec<u8>,
    /// Plaintext handshake bytes not yet parsed (ClientHello /
    /// client Finished may span records).
    hs_buf: Vec<u8>,
    transcript: Vec<u8>,
    handshake_secret: [u8; 32],
    client_hs_secret: [u8; 32],
    server_hs_secret: [u8; 32],
    client_app_secret: [u8; 32],
    server_app_secret: [u8; 32],
    client_hs_key: [u8; CHACHA_KEY_SIZE],
    client_hs_iv: [u8; NONCE_SIZE],
    server_hs_key: [u8; CHACHA_KEY_SIZE],
    server_hs_iv: [u8; NONCE_SIZE],
    client_app_key: [u8; CHACHA_KEY_SIZE],
    client_app_iv: [u8; NONCE_SIZE],
    server_app_key: [u8; CHACHA_KEY_SIZE],
    server_app_iv: [u8; NONCE_SIZE],
    client_hs_seq: u64,
    server_hs_seq: u64,
    client_app_seq: u64,
    server_app_seq: u64,
    pending_alert: Vec<u8>,
}

fn expand_key(secret: &[u8; 32]) -> [u8; CHACHA_KEY_SIZE] {
    let v = hkdf::expand_label(secret, hkdf::labels::KEY, &[], CHACHA_KEY_SIZE as u16);
    let mut out = [0u8; CHACHA_KEY_SIZE];
    out.copy_from_slice(&v);
    out
}

fn expand_iv(secret: &[u8; 32]) -> [u8; NONCE_SIZE] {
    let v = hkdf::expand_label(secret, hkdf::labels::IV, &[], NONCE_SIZE as u16);
    let mut out = [0u8; NONCE_SIZE];
    out.copy_from_slice(&v);
    out
}

fn nonce(iv: &[u8; NONCE_SIZE], seq: u64) -> [u8; NONCE_SIZE] {
    let mut nonce = *iv;
    let seq_bytes = seq.to_be_bytes();
    for i in 0..8 {
        nonce[NONCE_SIZE - 8 + i] ^= seq_bytes[i];
    }
    nonce
}

fn handshake_message(msg_type: u8, body: &[u8]) -> Vec<u8> {
    let mut msg = Vec::with_capacity(4 + body.len());
    msg.push(msg_type);
    msg.extend_from_slice(&u24_len(body.len()));
    msg.extend_from_slice(body);
    msg
}

impl TlsServerSession {
    pub fn new(identity: &ServerIdentity) -> Self {
        Self {
            identity_cert: identity.cert_der.clone(),
            identity_key: identity.private_key,
            phase: Phase::ClientHello,
            rx_buf: Vec::new(),
            hs_buf: Vec::new(),
            transcript: Vec::new(),
            handshake_secret: [0; 32],
            client_hs_secret: [0; 32],
            server_hs_secret: [0; 32],
            client_app_secret: [0; 32],
            server_app_secret: [0; 32],
            client_hs_key: [0; CHACHA_KEY_SIZE],
            client_hs_iv: [0; NONCE_SIZE],
            server_hs_key: [0; CHACHA_KEY_SIZE],
            server_hs_iv: [0; NONCE_SIZE],
            client_app_key: [0; CHACHA_KEY_SIZE],
            client_app_iv: [0; NONCE_SIZE],
            server_app_key: [0; CHACHA_KEY_SIZE],
            server_app_iv: [0; NONCE_SIZE],
            client_hs_seq: 0,
            server_hs_seq: 0,
            client_app_seq: 0,
            server_app_seq: 0,
            pending_alert: Vec::new(),
        }
    }

    pub fn is_established(&self) -> bool {
        self.phase == Phase::Established
    }

    pub fn is_closed(&self) -> bool {
        self.phase == Phase::Closed
    }

    /// Feed raw TCP bytes. Returns (wire bytes to send, decrypted
    /// application plaintext). On error the session is dead; any
    /// alert to send is in the wire bytes of the Ok path taken
    /// just before the error surfaced... in practice: when this
    /// returns Err, `take_alert` holds the alert record to flush
    /// before closing, if one was generated.
    pub fn feed(&mut self, bytes: &[u8]) -> Result<(Vec<u8>, Vec<u8>), TlsError> {
        if self.phase == Phase::Closed {
            return Err(TlsError::IoError);
        }
        self.rx_buf.extend_from_slice(bytes);
        let mut wire = Vec::new();
        let mut plain = Vec::new();
        loop {
            // Need a complete record.
            if self.rx_buf.len() < 5 {
                break;
            }
            let ct = self.rx_buf[0];
            let len = u16::from_be_bytes([self.rx_buf[3], self.rx_buf[4]]) as usize;
            if len > MAX_RECORD_LEN {
                self.phase = Phase::Closed;
                return Err(TlsError::InvalidMessage);
            }
            if self.rx_buf.len() < 5 + len {
                break;
            }
            let header: [u8; 5] = self.rx_buf[..5].try_into().unwrap();
            let mut fragment: Vec<u8> = self.rx_buf[5..5 + len].to_vec();
            self.rx_buf.drain(..5 + len);

            match ct {
                20 => continue, // ChangeCipherSpec: skip (middlebox compat)
                21 => {
                    // Plaintext alert: only valid pre-handshake;
                    // either way the peer is done.
                    self.phase = Phase::Closed;
                    return Err(TlsError::AlertReceived);
                }
                22 => {
                    // Plaintext handshake: only the ClientHello.
                    if self.phase != Phase::ClientHello {
                        self.phase = Phase::Closed;
                        return Err(TlsError::InvalidMessage);
                    }
                    self.hs_buf.extend_from_slice(&fragment);
                    if let Some((msg_type, body, raw)) = self.take_handshake_message()? {
                        if msg_type != 1 {
                            self.phase = Phase::Closed;
                            return Err(TlsError::InvalidMessage);
                        }
                        self.transcript.extend_from_slice(&raw);
                        match self.process_client_hello(&body) {
                            Ok(flight) => wire.extend_from_slice(&flight),
                            Err(e) => {
                                wire.extend_from_slice(&self.alert_record(2, alert_for(e)));
                                self.phase = Phase::Closed;
                                // Hand the caller the alert to flush
                                // by returning it as wire bytes with
                                // an empty plaintext, then erroring
                                // on the next feed. Simpler: stash
                                // and report via a dedicated path.
                                self.pending_alert = wire;
                                return Err(e);
                            }
                        }
                    }
                }
                23 => {
                    // Encrypted record: handshake keys before the
                    // client Finished, application keys after.
                    let (inner_type, content) = self.decrypt_record(&header, &mut fragment)?;
                    match inner_type {
                        22 => {
                            self.hs_buf.extend_from_slice(&content);
                            while let Some((msg_type, body, raw)) =
                                self.take_handshake_message()?
                            {
                                self.handle_encrypted_handshake(
                                    msg_type, &body, &raw, &mut wire,
                                )?;
                            }
                        }
                        23 => {
                            if self.phase != Phase::Established {
                                self.phase = Phase::Closed;
                                return Err(TlsError::InvalidMessage);
                            }
                            plain.extend_from_slice(&content);
                        }
                        21 => {
                            // Alert: close_notify or fatal; either
                            // way the peer is done. Plaintext
                            // already collected is still delivered
                            // on the next feed... no: deliver now
                            // by returning Ok with what we have and
                            // marking closed; the caller checks
                            // is_closed after draining plaintext.
                            self.phase = Phase::Closed;
                            return Ok((wire, plain));
                        }
                        _ => {
                            self.phase = Phase::Closed;
                            return Err(TlsError::InvalidMessage);
                        }
                    }
                }
                _ => {
                    self.phase = Phase::Closed;
                    return Err(TlsError::InvalidMessage);
                }
            }
        }
        Ok((wire, plain))
    }

    /// Alert record generated by the last failed `feed`, to flush
    /// before closing the TCP connection.
    pub fn take_pending_alert(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.pending_alert)
    }

    fn take_handshake_message(&mut self) -> Result<Option<(u8, Vec<u8>, Vec<u8>)>, TlsError> {
        if self.hs_buf.len() < 4 {
            return Ok(None);
        }
        let len = ((self.hs_buf[1] as usize) << 16)
            | ((self.hs_buf[2] as usize) << 8)
            | self.hs_buf[3] as usize;
        if len > 64 * 1024 {
            self.phase = Phase::Closed;
            return Err(TlsError::InvalidMessage);
        }
        if self.hs_buf.len() < 4 + len {
            return Ok(None);
        }
        let raw: Vec<u8> = self.hs_buf[..4 + len].to_vec();
        let body: Vec<u8> = self.hs_buf[4..4 + len].to_vec();
        let msg_type = self.hs_buf[0];
        self.hs_buf.drain(..4 + len);
        Ok(Some((msg_type, body, raw)))
    }

    fn alert_record(&self, level: u8, description: u8) -> Vec<u8> {
        // Plaintext alert (pre-key-schedule failures only).
        let mut out = Vec::with_capacity(7);
        out.extend_from_slice(&record_header(ContentType::Alert, 2));
        out.push(level);
        out.push(description);
        out
    }

    fn decrypt_record(
        &mut self,
        header: &[u8; 5],
        fragment: &mut [u8],
    ) -> Result<(u8, Vec<u8>), TlsError> {
        if fragment.len() < 16 {
            self.phase = Phase::Closed;
            return Err(TlsError::DecryptError);
        }
        let (key, iv, seq) = match self.phase {
            Phase::ClientFinished => (
                self.client_hs_key,
                self.client_hs_iv,
                self.client_hs_seq,
            ),
            Phase::Established => (
                self.client_app_key,
                self.client_app_iv,
                self.client_app_seq,
            ),
            _ => {
                self.phase = Phase::Closed;
                return Err(TlsError::InvalidMessage);
            }
        };
        let (ct, tag) = fragment.split_at_mut(fragment.len() - 16);
        let mut tag_arr = [0u8; 16];
        tag_arr.copy_from_slice(tag);
        let ok = ChaCha20Poly1305::decrypt_in_place(
            &key,
            &nonce(&iv, seq),
            header,
            ct,
            &tag_arr,
        );
        if !ok {
            self.phase = Phase::Closed;
            return Err(TlsError::BadRecordMac);
        }
        match self.phase {
            Phase::ClientFinished => self.client_hs_seq += 1,
            _ => self.client_app_seq += 1,
        }
        let mut end = ct.len();
        while end > 0 && ct[end - 1] == 0 {
            end -= 1;
        }
        if end == 0 {
            self.phase = Phase::Closed;
            return Err(TlsError::InvalidMessage);
        }
        Ok((ct[end - 1], ct[..end - 1].to_vec()))
    }

    fn encrypt_record(
        &mut self,
        handshake_keys: bool,
        inner_type: u8,
        plaintext: &[u8],
    ) -> Vec<u8> {
        let mut inner = plaintext.to_vec();
        inner.push(inner_type);
        let (key, iv, seq) = if handshake_keys {
            let seq = self.server_hs_seq;
            self.server_hs_seq += 1;
            (self.server_hs_key, self.server_hs_iv, seq)
        } else {
            let seq = self.server_app_seq;
            self.server_app_seq += 1;
            (self.server_app_key, self.server_app_iv, seq)
        };
        let aad = record_header(
            ContentType::ApplicationData,
            (inner.len() + 16) as u16,
        );
        let tag = ChaCha20Poly1305::encrypt_in_place(
            &key,
            &nonce(&iv, seq),
            &aad,
            &mut inner,
        );
        let mut out = Vec::with_capacity(5 + inner.len() + 16);
        out.extend_from_slice(&aad);
        out.extend_from_slice(&inner);
        out.extend_from_slice(&tag);
        out
    }

    /// Encrypt application data into TLS records (≤16 KiB each).
    pub fn encrypt_app(&mut self, plaintext: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(plaintext.len() + 64);
        for chunk in plaintext.chunks(16384) {
            out.extend_from_slice(&self.encrypt_record(false, 23, chunk));
        }
        if plaintext.is_empty() {
            out.extend_from_slice(&self.encrypt_record(false, 23, &[]));
        }
        out
    }

    /// Encrypted close_notify record, for a clean shutdown.
    pub fn close_notify(&mut self) -> Vec<u8> {
        if self.phase == Phase::Established {
            self.phase = Phase::Closed;
            self.encrypt_record(false, 21, &[1, 0])
        } else {
            self.phase = Phase::Closed;
            Vec::new()
        }
    }

    fn handle_encrypted_handshake(
        &mut self,
        msg_type: u8,
        body: &[u8],
        raw: &[u8],
        _wire: &mut Vec<u8>,
    ) -> Result<(), TlsError> {
        match (self.phase, msg_type) {
            (Phase::ClientFinished, 20) => {
                // Verify client Finished over CH..server Finished
                // (the transcript as it stands, before this msg).
                let key = finished_key(&self.client_hs_secret);
                let expected = sha256::hmac(&key, &sha256::hash(&self.transcript));
                if !crate::crypto::constant_time_eq(&expected, body) {
                    println!("[tls-server] client Finished MAC mismatch");
                    self.phase = Phase::Closed;
                    return Err(TlsError::BadFinished);
                }
                self.transcript.extend_from_slice(raw);
                self.phase = Phase::Established;
                println!("[tls-server] handshake complete (TLS 1.3, ChaCha20-Poly1305, X25519)");
                Ok(())
            }
            (Phase::Established, 24) => {
                // KeyUpdate: roll the client application secret.
                // body[0]: 0 = not requested, 1 = update requested
                // (we do not send our own KeyUpdate; our sending
                // keys stay valid, which the RFC permits).
                let next = hkdf::expand_label(
                    &self.client_app_secret,
                    b"traffic upd",
                    &[],
                    32,
                );
                self.client_app_secret.copy_from_slice(&next);
                self.client_app_key = expand_key(&self.client_app_secret);
                self.client_app_iv = expand_iv(&self.client_app_secret);
                self.client_app_seq = 0;
                Ok(())
            }
            _ => {
                println!(
                    "[tls-server] unexpected encrypted handshake message {} in phase {:?}",
                    msg_type, self.phase
                );
                self.phase = Phase::Closed;
                Err(TlsError::InvalidMessage)
            }
        }
    }

    /// Parse the ClientHello, derive secrets, and build the whole
    /// server flight (ServerHello, CCS, EncryptedExtensions,
    /// Certificate, CertificateVerify, Finished).
    fn process_client_hello(&mut self, body: &[u8]) -> Result<Vec<u8>, TlsError> {
        let hello = parse_client_hello(body)?;
        if !hello.offers_chacha {
            println!("[tls-server] client does not offer TLS_CHACHA20_POLY1305_SHA256");
            return Err(TlsError::UnsupportedCipherSuite);
        }
        if !hello.offers_tls13 {
            println!("[tls-server] client does not offer TLS 1.3");
            return Err(TlsError::UnsupportedVersion);
        }
        let Some(client_share) = hello.x25519_share else {
            println!("[tls-server] ClientHello has no X25519 key share (no HelloRetryRequest support)");
            return Err(TlsError::HandshakeFailure);
        };
        if !hello.offers_ecdsa_p256 {
            println!("[tls-server] client does not accept ecdsa_secp256r1_sha256 signatures");
            return Err(TlsError::UnsupportedSignatureScheme);
        }

        // ServerHello.
        let (server_private, server_public) = x25519::generate_keypair();
        let mut server_random = [0u8; 32];
        rng::fill_bytes(&mut server_random);
        let mut sh_body = Vec::new();
        sh_body.extend_from_slice(&0x0303u16.to_be_bytes());
        sh_body.extend_from_slice(&server_random);
        sh_body.push(hello.session_id.len() as u8);
        sh_body.extend_from_slice(&hello.session_id);
        sh_body.extend_from_slice(&0x1303u16.to_be_bytes()); // ChaCha20-Poly1305
        sh_body.push(0); // null compression
        let mut exts = Vec::new();
        exts.extend_from_slice(&0x002Bu16.to_be_bytes()); // supported_versions
        exts.extend_from_slice(&2u16.to_be_bytes());
        exts.extend_from_slice(&0x0304u16.to_be_bytes());
        exts.extend_from_slice(&0x0033u16.to_be_bytes()); // key_share
        exts.extend_from_slice(&36u16.to_be_bytes());
        exts.extend_from_slice(&0x001Du16.to_be_bytes()); // x25519
        exts.extend_from_slice(&32u16.to_be_bytes());
        exts.extend_from_slice(&server_public);
        sh_body.extend_from_slice(&(exts.len() as u16).to_be_bytes());
        sh_body.extend_from_slice(&exts);
        let server_hello = handshake_message(2, &sh_body);
        self.transcript.extend_from_slice(&server_hello);

        // Handshake secrets from the transcript CH..SH.
        let shared = x25519::shared_secret(&server_private, &client_share);
        if shared.iter().all(|&b| b == 0) {
            println!("[tls-server] X25519 shared secret is all zero (small-order point)");
            return Err(TlsError::HandshakeFailure);
        }
        let early_secret = hkdf::extract(&[0u8; 32], &[0u8; 32]);
        let derived = hkdf::derive_secret(&early_secret, hkdf::labels::DERIVED, &[]);
        self.handshake_secret = hkdf::extract(&derived, &shared);
        self.client_hs_secret = hkdf::derive_secret(
            &self.handshake_secret,
            hkdf::labels::CLIENT_HANDSHAKE_TRAFFIC,
            &self.transcript,
        );
        self.server_hs_secret = hkdf::derive_secret(
            &self.handshake_secret,
            hkdf::labels::SERVER_HANDSHAKE_TRAFFIC,
            &self.transcript,
        );
        self.client_hs_key = expand_key(&self.client_hs_secret);
        self.client_hs_iv = expand_iv(&self.client_hs_secret);
        self.server_hs_key = expand_key(&self.server_hs_secret);
        self.server_hs_iv = expand_iv(&self.server_hs_secret);

        // EncryptedExtensions (no extensions selected).
        let ee = handshake_message(8, &0u16.to_be_bytes());
        self.transcript.extend_from_slice(&ee);

        // Certificate: empty context, one entry, empty extensions.
        let mut cert_body = Vec::new();
        cert_body.push(0); // certificate_request_context
        let mut entry = Vec::new();
        entry.extend_from_slice(&u24_len(self.identity_cert.len()));
        entry.extend_from_slice(&self.identity_cert);
        entry.extend_from_slice(&0u16.to_be_bytes());
        cert_body.extend_from_slice(&u24_len(entry.len()));
        cert_body.extend_from_slice(&entry);
        let certificate = handshake_message(11, &cert_body);
        self.transcript.extend_from_slice(&certificate);

        // CertificateVerify: ECDSA P-256 over the RFC 8446
        // §4.4.3 signed content.
        let mut signed = alloc::vec![0x20u8; 64];
        signed.extend_from_slice(b"TLS 1.3, server CertificateVerify");
        signed.push(0);
        signed.extend_from_slice(&sha256::hash(&self.transcript));
        let digest = sha256::hash(&signed);
        let (r, s) = ecdsa::sign_p256(&self.identity_key, &digest)
            .ok_or(TlsError::HandshakeFailure)?;
        let signature = der_seq(&[der_int(&r), der_int(&s)]);
        let mut cv_body = Vec::new();
        cv_body.extend_from_slice(&0x0403u16.to_be_bytes()); // ecdsa_secp256r1_sha256
        cv_body.extend_from_slice(&(signature.len() as u16).to_be_bytes());
        cv_body.extend_from_slice(&signature);
        let cert_verify = handshake_message(15, &cv_body);
        self.transcript.extend_from_slice(&cert_verify);

        // Finished.
        let verify_data = sha256::hmac(
            &finished_key(&self.server_hs_secret),
            &sha256::hash(&self.transcript),
        );
        let finished = handshake_message(20, &verify_data);
        self.transcript.extend_from_slice(&finished);

        // Application secrets from CH..server Finished.
        let derived = hkdf::derive_secret(
            &self.handshake_secret,
            hkdf::labels::DERIVED,
            &[],
        );
        let master_secret = hkdf::extract(&derived, &[0u8; 32]);
        self.client_app_secret = hkdf::derive_secret(
            &master_secret,
            hkdf::labels::CLIENT_APPLICATION_TRAFFIC,
            &self.transcript,
        );
        self.server_app_secret = hkdf::derive_secret(
            &master_secret,
            hkdf::labels::SERVER_APPLICATION_TRAFFIC,
            &self.transcript,
        );
        self.client_app_key = expand_key(&self.client_app_secret);
        self.client_app_iv = expand_iv(&self.client_app_secret);
        self.server_app_key = expand_key(&self.server_app_secret);
        self.server_app_iv = expand_iv(&self.server_app_secret);

        // Assemble the flight: ServerHello record, CCS record
        // (middlebox compat), one encrypted record carrying
        // EE+Certificate+CertificateVerify+Finished.
        let mut flight = Vec::new();
        flight.extend_from_slice(&record_header(
            ContentType::Handshake,
            server_hello.len() as u16,
        ));
        flight.extend_from_slice(&server_hello);
        flight.extend_from_slice(&record_header(ContentType::ChangeCipherSpec, 1));
        flight.push(1);
        let mut encrypted_plain = Vec::new();
        encrypted_plain.extend_from_slice(&ee);
        encrypted_plain.extend_from_slice(&certificate);
        encrypted_plain.extend_from_slice(&cert_verify);
        encrypted_plain.extend_from_slice(&finished);
        flight.extend_from_slice(&self.encrypt_record(true, 22, &encrypted_plain));

        self.phase = Phase::ClientFinished;
        Ok(flight)
    }
}

fn finished_key(secret: &[u8; 32]) -> [u8; 32] {
    let v = hkdf::expand_label(secret, hkdf::labels::FINISHED, &[], 32);
    let mut out = [0u8; 32];
    out.copy_from_slice(&v);
    out
}

fn alert_for(error: TlsError) -> u8 {
    match error {
        TlsError::UnsupportedVersion => 70, // protocol_version
        TlsError::UnsupportedCipherSuite | TlsError::UnsupportedSignatureScheme => 40,
        _ => 40, // handshake_failure
    }
}

struct ClientHelloInfo {
    session_id: Vec<u8>,
    offers_chacha: bool,
    offers_tls13: bool,
    x25519_share: Option<[u8; 32]>,
    offers_ecdsa_p256: bool,
}

fn parse_client_hello(body: &[u8]) -> Result<ClientHelloInfo, TlsError> {
    let mut pos = 0usize;
    let need = |pos: usize, n: usize| -> Result<(), TlsError> {
        if body.len() < pos + n {
            Err(TlsError::InvalidMessage)
        } else {
            Ok(())
        }
    };
    need(pos, 2 + 32)?;
    pos += 2; // legacy_version
    pos += 32; // random
    need(pos, 1)?;
    let session_id_len = body[pos] as usize;
    pos += 1;
    need(pos, session_id_len)?;
    let session_id = body[pos..pos + session_id_len].to_vec();
    pos += session_id_len;
    need(pos, 2)?;
    let suites_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    need(pos, suites_len)?;
    let mut offers_chacha = false;
    for i in (0..suites_len).step_by(2) {
        if pos + i + 1 < body.len()
            && u16::from_be_bytes([body[pos + i], body[pos + i + 1]]) == 0x1303
        {
            offers_chacha = true;
        }
    }
    pos += suites_len;
    need(pos, 1)?;
    let compression_len = body[pos] as usize;
    pos += 1 + compression_len;
    need(pos, 2)?;
    let exts_len = u16::from_be_bytes([body[pos], body[pos + 1]]) as usize;
    pos += 2;
    need(pos, exts_len)?;
    let exts_end = pos + exts_len;

    let mut info = ClientHelloInfo {
        session_id,
        offers_chacha,
        offers_tls13: false,
        x25519_share: None,
        offers_ecdsa_p256: false,
    };
    while pos + 4 <= exts_end {
        let ext_type = u16::from_be_bytes([body[pos], body[pos + 1]]);
        let ext_len = u16::from_be_bytes([body[pos + 2], body[pos + 3]]) as usize;
        pos += 4;
        if pos + ext_len > exts_end {
            return Err(TlsError::InvalidMessage);
        }
        let data = &body[pos..pos + ext_len];
        match ext_type {
            0x002B => {
                // supported_versions: list length byte + versions.
                if !data.is_empty() {
                    let list_len = data[0] as usize;
                    for i in (0..list_len).step_by(2) {
                        if 1 + i + 1 < data.len()
                            && u16::from_be_bytes([data[1 + i], data[2 + i]]) == 0x0304
                        {
                            info.offers_tls13 = true;
                        }
                    }
                }
            }
            0x0033 => {
                // key_share: shares length u16, then entries of
                // group u16 + key length u16 + key.
                if data.len() >= 2 {
                    let shares_len =
                        u16::from_be_bytes([data[0], data[1]]) as usize;
                    let mut spos = 2usize;
                    let send = (2 + shares_len).min(data.len());
                    while spos + 4 <= send {
                        let group =
                            u16::from_be_bytes([data[spos], data[spos + 1]]);
                        let key_len =
                            u16::from_be_bytes([data[spos + 2], data[spos + 3]])
                                as usize;
                        spos += 4;
                        if spos + key_len > send {
                            break;
                        }
                        if group == 0x001D && key_len == 32 {
                            let mut share = [0u8; 32];
                            share.copy_from_slice(&data[spos..spos + 32]);
                            info.x25519_share = Some(share);
                        }
                        spos += key_len;
                    }
                }
            }
            0x000D => {
                // signature_algorithms: list length u16 + schemes.
                if data.len() >= 2 {
                    let list_len =
                        u16::from_be_bytes([data[0], data[1]]) as usize;
                    for i in (0..list_len).step_by(2) {
                        if 2 + i + 1 < data.len()
                            && u16::from_be_bytes([data[2 + i], data[3 + i]])
                                == 0x0403
                        {
                            info.offers_ecdsa_p256 = true;
                        }
                    }
                }
            }
            _ => {}
        }
        pos += ext_len;
    }
    Ok(info)
}
