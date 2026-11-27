use crate::error::{FocodeError, Result};
use mzstd::dictionary::{DecodeDictionary, DictionaryBuilder, DictionaryContent};
use mzstd::{Compressor, Decompressor, EncoderConfig, Level};
use std::collections::HashMap;

/// Output of Stage 2 (Adaptive Compression + Global Integrity Checksum).
#[derive(Debug, Clone)]
pub struct CompressedPayload {
    /// Compressed (or raw if incompressible) bytes followed by 4-byte truncated BLAKE3 checksum.
    pub data_with_checksum: Vec<u8>,
    pub compressed: bool,
    pub has_dict: bool,
    pub checksum32: u32,
}

/// Compute 32-bit truncated BLAKE3 global integrity checksum.
pub fn blake3_checksum32(data: &[u8]) -> u32 {
    let hash = blake3::hash(data);
    let bytes = hash.as_bytes();
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

/// Compress `input` with Zstandard (levels 19..=22 recommended), optional shared dictionary,
/// incompressible guard (`compressed = false` when Zstd does not shrink), and trailing 32-bit BLAKE3 checksum.
pub fn compress_adaptive(
    input: &[u8],
    level: i32,
    dictionary: Option<&[u8]>,
) -> Result<CompressedPayload> {
    let clamped_level = level.clamp(1, 22);
    let zstd_level = Level::try_from(clamped_level)
        .map_err(|e| FocodeError::Compression(format!("invalid zstd level {clamped_level}: {e}")))?;
    let cfg = EncoderConfig::default().with_level(zstd_level);

    let compressed_bytes = if let Some(dict_bytes) = dictionary {
        let prepared = DictionaryBuilder::new(dict_bytes)
            .with_content(DictionaryContent::Auto)
            .with_config(cfg.clone())
            .build()
            .map_err(|e| FocodeError::Compression(format!("dictionary build failed: {e}")))?;
        let mut comp = Compressor::new(cfg)
            .map_err(|e| FocodeError::Compression(format!("compressor init failed: {e}")))?;
        comp.compress_with_dictionary(&prepared, input)
            .map_err(|e| FocodeError::Compression(format!("zstd dict compress failed: {e}")))?
    } else {
        let mut comp = Compressor::new(cfg)
            .map_err(|e| FocodeError::Compression(format!("compressor init failed: {e}")))?;
        comp.compress(input)
            .map_err(|e| FocodeError::Compression(format!("zstd compress failed: {e}")))?
    };

    // Incompressible data guard: keep raw bytes if Zstd did not reduce size.
    let (body, compressed, has_dict) = if compressed_bytes.len() < input.len() {
        (compressed_bytes, true, dictionary.is_some())
    } else {
        (input.to_vec(), false, false)
    };

    // Global 32-bit BLAKE3 integrity checksum over the payload body (pre-fountain/ECC).
    let checksum32 = blake3_checksum32(&body);
    let mut data_with_checksum = Vec::with_capacity(body.len() + 4);
    data_with_checksum.extend_from_slice(&body);
    data_with_checksum.extend_from_slice(&checksum32.to_le_bytes());

    Ok(CompressedPayload {
        data_with_checksum,
        compressed,
        has_dict,
        checksum32,
    })
}

/// Verify trailing 32-bit BLAKE3 checksum and decompress if `compressed == true`.
pub fn decompress_and_verify(
    data_with_checksum: &[u8],
    compressed: bool,
    dictionary: Option<&[u8]>,
) -> Result<Vec<u8>> {
    if data_with_checksum.len() < 4 {
        return Err(FocodeError::Compression(
            "payload too short for 32-bit checksum".into(),
        ));
    }
    let split = data_with_checksum.len() - 4;
    let body = &data_with_checksum[..split];
    let expected = u32::from_le_bytes([
        data_with_checksum[split],
        data_with_checksum[split + 1],
        data_with_checksum[split + 2],
        data_with_checksum[split + 3],
    ]);
    let actual = blake3_checksum32(body);
    if expected != actual {
        return Err(FocodeError::ChecksumMismatch { expected, actual });
    }

    if !compressed {
        return Ok(body.to_vec());
    }

    let mut decomp = Decompressor::default();
    if let Some(dict_bytes) = dictionary {
        let parsed = DecodeDictionary::new(dict_bytes, DictionaryContent::Auto)
            .map_err(|e| FocodeError::Compression(format!("dictionary parse failed: {e}")))?;
        decomp
            .decompress_with_dictionary(&parsed, body)
            .map_err(|e| FocodeError::Compression(format!("zstd dict decompress failed: {e}")))
    } else {
        decomp
            .decompress(body)
            .map_err(|e| FocodeError::Compression(format!("zstd decompress failed: {e}")))
    }
}

/// Train a raw-content Zstandard shared dictionary from a collection of sample payloads
/// (e.g., Xray/V2Ray configs) by selecting the most frequent repeated n-gram substrings.
/// Works in pure Rust across native and WASM targets without external C libraries.
pub fn train_shared_dictionary(samples: &[Vec<u8>], max_dict_bytes: usize) -> Result<Vec<u8>> {
    if samples.is_empty() {
        return Err(FocodeError::Compression(
            "at least one sample is required to train a dictionary".into(),
        ));
    }
    let target_size = max_dict_bytes.clamp(1024, 112 * 1024);

    // Count frequent 32-byte and 16-byte chunks across samples.
    let mut freq: HashMap<&[u8], usize> = HashMap::new();
    for sample in samples {
        for chunk_len in [32usize, 16usize] {
            if sample.len() < chunk_len {
                continue;
            }
            let step = (chunk_len / 4).max(1);
            let mut i = 0;
            while i + chunk_len <= sample.len() {
                *freq.entry(&sample[i..i + chunk_len]).or_insert(0) += 1;
                i += step;
            }
        }
    }

    let mut scored: Vec<(&[u8], usize)> = freq
        .into_iter()
        .filter(|&(_, count)| count >= 2)
        .map(|(slice, count)| (slice, count * slice.len()))
        .collect();
    scored.sort_by(|a, b| b.1.cmp(&a.1));

    // Zstd references the END of the raw dictionary with smallest offsets,
    // so place highest-value fragments at the end of the dictionary buffer.
    let mut chosen: Vec<&[u8]> = Vec::new();
    let mut total = 0usize;
    for (frag, _) in scored {
        if total + frag.len() > target_size {
            continue;
        }
        chosen.push(frag);
        total += frag.len();
        if total + 16 >= target_size {
            break;
        }
    }

    // Fallback if samples were very small or had few repeats: concatenate sample prefixes.
    if chosen.is_empty() {
        let mut dict = Vec::with_capacity(target_size);
        for s in samples {
            let take = (target_size - dict.len()).min(s.len());
            dict.extend_from_slice(&s[..take]);
            if dict.len() >= target_size {
                break;
            }
        }
        return Ok(dict);
    }

    chosen.reverse();
    let mut dict = Vec::with_capacity(total);
    for frag in chosen {
        dict.extend_from_slice(frag);
    }
    Ok(dict)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_compress_and_incompressible_guard() {
        let repetitive = b"{\"protocol\":\"vless\",\"security\":\"reality\"}".repeat(200);
        let c = compress_adaptive(&repetitive, 19, None).unwrap();
        assert!(c.compressed);
        assert!(c.data_with_checksum.len() < repetitive.len() / 10);
        let restored = decompress_and_verify(&c.data_with_checksum, c.compressed, None).unwrap();
        assert_eq!(restored, repetitive);

        // High-entropy incompressible bytes should bypass compression.
        let mut x: u64 = 0x1234_5678_9ABC_DEF0;
        let random_bytes: Vec<u8> = (0..1024)
            .map(|_| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                (x >> 56) as u8
            })
            .collect();
        let c2 = compress_adaptive(&random_bytes, 19, None).unwrap();
        assert!(!c2.compressed);
        let restored2 = decompress_and_verify(&c2.data_with_checksum, c2.compressed, None).unwrap();
        assert_eq!(restored2, random_bytes);
    }

    #[test]
    fn shared_dictionary_training_roundtrip() {
        let samples: Vec<Vec<u8>> = (0..10)
            .map(|i| {
                format!(
                    "{{\"outbounds\":[{{\"protocol\":\"vless\",\"streamSettings\":{{\"security\":\"reality\",\"serverName\":\"cdn-{i}.example.com\"}}}}]}}"
                )
                .into_bytes()
            })
            .collect();
        let dict = train_shared_dictionary(&samples, 4096).unwrap();
        assert!(!dict.is_empty());
        let c = compress_adaptive(&samples[0], 19, Some(&dict)).unwrap();
        let restored =
            decompress_and_verify(&c.data_with_checksum, c.compressed, Some(&dict)).unwrap();
        assert_eq!(restored, samples[0]);
    }
}
