use crate::config::PayloadKind;
use crate::error::{FocodeError, Result};
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};
use base64::Engine;
use ciborium::Value as CborValue;
use serde_json::{Map as JsonMap, Number as JsonNumber, Value as JsonValue};
use std::net::{Ipv4Addr, Ipv6Addr};
use uuid::Uuid;

/// CBOR custom tags for lossless compaction of structured binary strings.
const TAG_UUID_LOWER: u64 = 40001;
const TAG_UUID_UPPER: u64 = 40002;
const TAG_IPV4: u64 = 40003;
const TAG_IPV6: u64 = 40004;
const TAG_HEX_LOWER: u64 = 40005;
const TAG_HEX_UPPER: u64 = 40006;
const TAG_B64_STD: u64 = 40007;
const TAG_B64_STD_NOPAD: u64 = 40008;
const TAG_B64_URL: u64 = 40009;
const TAG_B64_URL_NOPAD: u64 = 40010;

/// Built-in table of frequent V2Ray/Xray and generic JSON keys mapped to compact integer IDs.
const FREQUENT_KEYS: &[&str] = &[
    "inbounds",
    "outbounds",
    "routing",
    "settings",
    "streamSettings",
    "protocol",
    "vless",
    "vmess",
    "trojan",
    "shadowsocks",
    "realitySettings",
    "tlsSettings",
    "wsSettings",
    "grpcSettings",
    "xhttpSettings",
    "httpSettings",
    "tcpSettings",
    "kcpSettings",
    "quicSettings",
    "publicKey",
    "privateKey",
    "shortId",
    "shortIds",
    "fingerprint",
    "serverName",
    "serverNames",
    "address",
    "port",
    "id",
    "encryption",
    "flow",
    "network",
    "security",
    "clients",
    "users",
    "vnext",
    "servers",
    "rules",
    "domain",
    "ip",
    "outboundTag",
    "inboundTag",
    "tag",
    "listen",
    "sniffing",
    "destOverride",
    "enabled",
    "log",
    "loglevel",
    "access",
    "error",
    "dns",
    "policy",
    "levels",
    "system",
    "stats",
    "api",
    "services",
    "freedom",
    "blackhole",
    "direct",
    "proxy",
    "block",
    "type",
    "method",
    "password",
    "level",
    "email",
    "alterId",
    "alpn",
    "headers",
    "Host",
    "User-Agent",
    "path",
    "serviceName",
    "multiMode",
    "mux",
    "concurrency",
    "sockopt",
    "mark",
    "tcpFastOpen",
    "tproxy",
    "domainStrategy",
    "domainMatcher",
    "balancers",
    "selector",
    "strategy",
    "dest",
    "xver",
    "spiderX",
    "show",
    "allowInsecure",
    "certificates",
    "certificate",
    "key",
    "cert",
    "mlkem",
    "mldsa",
    "mlkem1024",
    "mldsa65",
    "pqc",
    "kemPublicKey",
    "kemPrivateKey",
    "dsaPublicKey",
    "dsaSignature",
    "pqv",
    "fragment",
    "packets",
    "length",
    "interval",
    "noises",
    "rand",
    "delay",
    "extra",
    "mode",
    "host",
    "name",
    "value",
    "data",
    "meta",
    "version",
];

fn lookup_key_id(key: &str) -> Option<u64> {
    FREQUENT_KEYS
        .iter()
        .position(|&k| k == key)
        .map(|idx| idx as u64)
}

fn lookup_key_str(id: u64) -> Option<&'static str> {
    FREQUENT_KEYS.get(id as usize).copied()
}

/// Pack input bytes according to `PayloadKind`.
pub fn pack(input: &[u8], kind: PayloadKind) -> Result<Vec<u8>> {
    match kind {
        PayloadKind::RawBytes => Ok(input.to_vec()),
        PayloadKind::StructuredJson => pack_json_bytes(input),
    }
}

/// Unpack bytes back to the original format according to `PayloadKind`.
pub fn unpack(packed: &[u8], kind: PayloadKind) -> Result<Vec<u8>> {
    match kind {
        PayloadKind::RawBytes => Ok(packed.to_vec()),
        PayloadKind::StructuredJson => unpack_json_bytes(packed),
    }
}

/// Pack UTF-8 JSON bytes into schema-aware compact CBOR.
pub fn pack_json_bytes(json_bytes: &[u8]) -> Result<Vec<u8>> {
    let value: JsonValue = serde_json::from_slice(json_bytes)
        .map_err(|e| FocodeError::Packing(format!("invalid JSON input: {e}")))?;
    let cbor = json_to_cbor(&value);
    let mut out = Vec::with_capacity(json_bytes.len() / 2);
    ciborium::into_writer(&cbor, &mut out)
        .map_err(|e| FocodeError::Packing(format!("CBOR serialization failed: {e}")))?;
    Ok(out)
}

/// Unpack schema-aware compact CBOR back to JSON bytes.
pub fn unpack_json_bytes(cbor_bytes: &[u8]) -> Result<Vec<u8>> {
    let cbor: CborValue = ciborium::from_reader(cbor_bytes)
        .map_err(|e| FocodeError::Packing(format!("CBOR deserialization failed: {e}")))?;
    let value = cbor_to_json(&cbor)?;
    serde_json::to_vec(&value)
        .map_err(|e| FocodeError::Packing(format!("JSON serialization failed: {e}")))
}

fn compact_string(s: &str) -> CborValue {
    // 1. Canonical 36-char UUID -> 16 raw bytes.
    if s.len() == 36 {
        if let Ok(u) = Uuid::parse_str(s) {
            let lower = u.hyphenated().to_string();
            if s == lower {
                return CborValue::Tag(TAG_UUID_LOWER, Box::new(CborValue::Bytes(u.as_bytes().to_vec())));
            }
            if s == lower.to_ascii_uppercase() {
                return CborValue::Tag(TAG_UUID_UPPER, Box::new(CborValue::Bytes(u.as_bytes().to_vec())));
            }
        }
    }

    // 2. Canonical IPv4 -> 4 raw bytes.
    if s.len() >= 7 && s.len() <= 15 && s.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        if let Ok(ip) = s.parse::<Ipv4Addr>() {
            if ip.to_string() == s {
                return CborValue::Tag(TAG_IPV4, Box::new(CborValue::Bytes(ip.octets().to_vec())));
            }
        }
    }

    // 3. Canonical IPv6 -> 16 raw bytes.
    if s.len() >= 2 && s.len() <= 39 && s.contains(':') {
        if let Ok(ip) = s.parse::<Ipv6Addr>() {
            if ip.to_string() == s {
                return CborValue::Tag(TAG_IPV6, Box::new(CborValue::Bytes(ip.octets().to_vec())));
            }
        }
    }

    // 4. Long uniform-case hex strings (>= 16 hex chars, even length) -> raw bytes.
    if s.len() >= 16 && s.len() % 2 == 0 {
        let is_lower_hex = s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        let is_upper_hex = s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b));
        if is_lower_hex {
            if let Ok(raw) = hex::decode(s) {
                return CborValue::Tag(TAG_HEX_LOWER, Box::new(CborValue::Bytes(raw)));
            }
        } else if is_upper_hex {
            if let Ok(raw) = hex::decode(s) {
                return CborValue::Tag(TAG_HEX_UPPER, Box::new(CborValue::Bytes(raw)));
            }
        }
    }

    // 5. Base64 / Base64URL strings (>= 16 chars, e.g. ML-KEM / ML-DSA keys & certs) -> raw bytes.
    // Verified by exact round-trip re-encoding to guarantee 100% lossless restoration.
    if s.len() >= 16 {
        let is_std_chars = s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'=');
        let is_url_chars = s
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'=');

        if is_std_chars {
            if s.contains('=') {
                if let Ok(raw) = STANDARD.decode(s) {
                    if STANDARD.encode(&raw) == s {
                        return CborValue::Tag(TAG_B64_STD, Box::new(CborValue::Bytes(raw)));
                    }
                }
            } else if let Ok(raw) = STANDARD_NO_PAD.decode(s) {
                if STANDARD_NO_PAD.encode(&raw) == s {
                    return CborValue::Tag(TAG_B64_STD_NOPAD, Box::new(CborValue::Bytes(raw)));
                }
            }
        } else if is_url_chars {
            if s.contains('=') {
                if let Ok(raw) = URL_SAFE.decode(s) {
                    if URL_SAFE.encode(&raw) == s {
                        return CborValue::Tag(TAG_B64_URL, Box::new(CborValue::Bytes(raw)));
                    }
                }
            } else if let Ok(raw) = URL_SAFE_NO_PAD.decode(s) {
                if URL_SAFE_NO_PAD.encode(&raw) == s {
                    return CborValue::Tag(TAG_B64_URL_NOPAD, Box::new(CborValue::Bytes(raw)));
                }
            }
        }
    }

    CborValue::Text(s.to_owned())
}

fn json_to_cbor(val: &JsonValue) -> CborValue {
    match val {
        JsonValue::Null => CborValue::Null,
        JsonValue::Bool(b) => CborValue::Bool(*b),
        JsonValue::Number(n) => {
            if let Some(u) = n.as_u64() {
                CborValue::Integer(u.into())
            } else if let Some(i) = n.as_i64() {
                CborValue::Integer(i.into())
            } else if let Some(f) = n.as_f64() {
                CborValue::Float(f)
            } else {
                CborValue::Null
            }
        }
        JsonValue::String(s) => compact_string(s),
        JsonValue::Array(arr) => CborValue::Array(arr.iter().map(json_to_cbor).collect()),
        JsonValue::Object(map) => {
            let entries = map
                .iter()
                .map(|(k, v)| {
                    let key_cbor = match lookup_key_id(k) {
                        Some(id) => CborValue::Integer(id.into()),
                        None => CborValue::Text(k.clone()),
                    };
                    (key_cbor, json_to_cbor(v))
                })
                .collect();
            CborValue::Map(entries)
        }
    }
}

fn cbor_to_json(val: &CborValue) -> Result<JsonValue> {
    match val {
        CborValue::Null => Ok(JsonValue::Null),
        CborValue::Bool(b) => Ok(JsonValue::Bool(*b)),
        CborValue::Integer(int) => {
            let i128_val: i128 = (*int).into();
            if let Ok(u) = u64::try_from(i128_val) {
                Ok(JsonValue::Number(JsonNumber::from(u)))
            } else if let Ok(i) = i64::try_from(i128_val) {
                Ok(JsonValue::Number(JsonNumber::from(i)))
            } else {
                Err(FocodeError::Packing(format!(
                    "integer out of JSON range: {i128_val}"
                )))
            }
        }
        CborValue::Float(f) => JsonNumber::from_f64(*f)
            .map(JsonValue::Number)
            .ok_or_else(|| FocodeError::Packing("non-finite float in CBOR".into())),
        CborValue::Text(s) => Ok(JsonValue::String(s.clone())),
        CborValue::Bytes(b) => Ok(JsonValue::String(STANDARD.encode(b))),
        CborValue::Tag(tag, inner) => {
            let raw = match inner.as_ref() {
                CborValue::Bytes(b) => b,
                _ => {
                    return Err(FocodeError::Packing(format!(
                        "expected byte payload for tag {tag}"
                    )))
                }
            };
            let restored = match *tag {
                TAG_UUID_LOWER => {
                    let arr: [u8; 16] = raw
                        .as_slice()
                        .try_into()
                        .map_err(|_| FocodeError::Packing("invalid UUID byte length".into()))?;
                    Uuid::from_bytes(arr).hyphenated().to_string()
                }
                TAG_UUID_UPPER => {
                    let arr: [u8; 16] = raw
                        .as_slice()
                        .try_into()
                        .map_err(|_| FocodeError::Packing("invalid UUID byte length".into()))?;
                    Uuid::from_bytes(arr)
                        .hyphenated()
                        .to_string()
                        .to_ascii_uppercase()
                }
                TAG_IPV4 => {
                    let arr: [u8; 4] = raw
                        .as_slice()
                        .try_into()
                        .map_err(|_| FocodeError::Packing("invalid IPv4 byte length".into()))?;
                    Ipv4Addr::from(arr).to_string()
                }
                TAG_IPV6 => {
                    let arr: [u8; 16] = raw
                        .as_slice()
                        .try_into()
                        .map_err(|_| FocodeError::Packing("invalid IPv6 byte length".into()))?;
                    Ipv6Addr::from(arr).to_string()
                }
                TAG_HEX_LOWER => hex::encode(raw),
                TAG_HEX_UPPER => hex::encode_upper(raw),
                TAG_B64_STD => STANDARD.encode(raw),
                TAG_B64_STD_NOPAD => STANDARD_NO_PAD.encode(raw),
                TAG_B64_URL => URL_SAFE.encode(raw),
                TAG_B64_URL_NOPAD => URL_SAFE_NO_PAD.encode(raw),
                other => {
                    return Err(FocodeError::Packing(format!("unknown CBOR tag {other}")));
                }
            };
            Ok(JsonValue::String(restored))
        }
        CborValue::Array(arr) => {
            let mut out = Vec::with_capacity(arr.len());
            for item in arr {
                out.push(cbor_to_json(item)?);
            }
            Ok(JsonValue::Array(out))
        }
        CborValue::Map(entries) => {
            let mut map = JsonMap::with_capacity(entries.len());
            for (k, v) in entries {
                let key_str = match k {
                    CborValue::Integer(int) => {
                        let id: i128 = (*int).into();
                        let id_u64 = u64::try_from(id).map_err(|_| {
                            FocodeError::Packing(format!("negative key ID {id}"))
                        })?;
                        lookup_key_str(id_u64)
                            .ok_or_else(|| {
                                FocodeError::Packing(format!("unknown key ID {id_u64}"))
                            })?
                            .to_owned()
                    }
                    CborValue::Text(s) => s.clone(),
                    _ => {
                        return Err(FocodeError::Packing(
                            "unsupported non-string/non-int map key".into(),
                        ))
                    }
                };
                map.insert(key_str, cbor_to_json(v)?);
            }
            Ok(JsonValue::Object(map))
        }
        _ => Err(FocodeError::Packing("unsupported CBOR value variant".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_structured_json_with_crypto_strings() {
        let sample = serde_json::json!({
            "inbounds": [{"listen": "127.0.0.1", "port": 10808, "protocol": "socks"}],
            "outbounds": [{
                "protocol": "vless",
                "settings": {
                    "vnext": [{
                        "address": "2001:db8::1",
                        "port": 443,
                        "users": [{
                            "id": "550e8400-e29b-41d4-a716-446655440000",
                            "encryption": "none",
                            "flow": "xtls-rprx-vision"
                        }]
                    }]
                },
                "streamSettings": {
                    "security": "reality",
                    "realitySettings": {
                        "publicKey": "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnop0",
                        "shortId": "0123456789abcdef0123456789abcdef",
                        "mlkem1024": STANDARD.encode([0xABu8; 1568]),
                        "mldsa65": URL_SAFE_NO_PAD.encode([0xCDu8; 1952])
                    }
                }
            }]
        });
        let raw_json = serde_json::to_vec(&sample).unwrap();
        let packed = pack(&raw_json, PayloadKind::StructuredJson).unwrap();
        assert!(
            packed.len() < raw_json.len() * 80 / 100,
            "expected significant packing reduction: {} vs {}",
            packed.len(),
            raw_json.len()
        );
        let unpacked = unpack(&packed, PayloadKind::StructuredJson).unwrap();
        let restored: JsonValue = serde_json::from_slice(&unpacked).unwrap();
        assert_eq!(sample, restored);
    }
}
