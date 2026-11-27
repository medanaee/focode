use crate::error::{FocodeError, Result};
use raptorq::{
    Decoder, Encoder, EncodingPacket, ObjectTransmissionInformation, PayloadId,
};
use std::collections::HashSet;

/// Systematic RaptorQ (RFC 6330) Fountain Code Encoder.
///
/// The first `K` droplets (`droplet_id = 0..K`) are exact systematic source symbols
/// (0% fountain overhead when no frames are dropped). Subsequent droplets (`droplet_id >= K`)
/// are deterministic repair symbols allowing recovery from any ~1.02 * K received frames.
pub struct FountainEncoder {
    source_blocks_k: u16,
    symbol_size: u16,
    encoder: Encoder,
    source_packets: Vec<Vec<u8>>,
}

impl FountainEncoder {
    /// Build a single-source-block RaptorQ encoder over `payload` (which is length-prefixed
    /// with a 4-byte little-endian original length and zero-padded to `K * symbol_size`).
    pub fn new(payload: &[u8], symbol_size: usize) -> Result<Self> {
        if symbol_size < 16 || symbol_size > u16::MAX as usize {
            return Err(FocodeError::Fountain(format!(
                "invalid symbol_size: {symbol_size}"
            )));
        }
        // Align symbol_size down to multiple of 8 (RaptorQ al=8 requirement).
        let aligned_sym = (symbol_size / 8) * 8;
        if aligned_sym == 0 {
            return Err(FocodeError::Fountain("symbol_size too small".into()));
        }

        let mut framed = Vec::with_capacity(4 + payload.len());
        framed.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        framed.extend_from_slice(payload);

        let k = framed.len().div_ceil(aligned_sym).max(1);
        if k > 1023 {
            return Err(FocodeError::Fountain(format!(
                "payload requires K={k} source blocks, exceeding 10-bit header limit (1023)"
            )));
        }
        let transfer_len = (k * aligned_sym) as u64;
        framed.resize(transfer_len as usize, 0);

        let oti = ObjectTransmissionInformation::new(transfer_len, aligned_sym as u16, 1, 1, 8);
        let encoder = Encoder::new(&framed, oti);
        let block_enc = &encoder.get_block_encoders()[0];
        let source_packets: Vec<Vec<u8>> = block_enc
            .source_packets()
            .into_iter()
            .map(|p| p.data().to_vec())
            .collect();

        Ok(Self {
            source_blocks_k: k as u16,
            symbol_size: aligned_sym as u16,
            encoder,
            source_packets,
        })
    }

    pub fn source_blocks_k(&self) -> u16 {
        self.source_blocks_k
    }

    pub fn symbol_size(&self) -> usize {
        self.symbol_size as usize
    }

    /// Generate the droplet bytes for any deterministic `droplet_id` (`0..=65535`).
    pub fn droplet(&self, droplet_id: u16) -> Vec<u8> {
        let idx = droplet_id as usize;
        if idx < self.source_packets.len() {
            return self.source_packets[idx].clone();
        }
        let repair_idx = (idx - self.source_packets.len()) as u32;
        let block_enc = &self.encoder.get_block_encoders()[0];
        let packets = block_enc.repair_packets(repair_idx, 1);
        packets[0].data().to_vec()
    }
}

/// Stateful RaptorQ Fountain Code Decoder for streaming reception.
pub struct FountainDecoder {
    source_blocks_k: u16,
    symbol_size: u16,
    decoder: Decoder,
    seen_droplets: HashSet<u16>,
    recovered: Option<Vec<u8>>,
}

impl FountainDecoder {
    pub fn new(source_blocks_k: u16, symbol_size: usize) -> Result<Self> {
        let aligned_sym = (symbol_size / 8) * 8;
        if source_blocks_k == 0 || source_blocks_k > 1023 || aligned_sym == 0 {
            return Err(FocodeError::Fountain(format!(
                "invalid fountain parameters: K={source_blocks_k}, symbol_size={symbol_size}"
            )));
        }
        let transfer_len = (source_blocks_k as u64) * (aligned_sym as u64);
        let oti = ObjectTransmissionInformation::new(transfer_len, aligned_sym as u16, 1, 1, 8);
        let decoder = Decoder::new(oti);

        Ok(Self {
            source_blocks_k,
            symbol_size: aligned_sym as u16,
            decoder,
            seen_droplets: HashSet::new(),
            recovered: None,
        })
    }

    pub fn source_blocks_k(&self) -> u16 {
        self.source_blocks_k
    }

    pub fn symbol_size(&self) -> usize {
        self.symbol_size as usize
    }

    pub fn unique_droplets_received(&self) -> usize {
        self.seen_droplets.len()
    }

    pub fn is_complete(&self) -> bool {
        self.recovered.is_some()
    }

    /// Push a validated droplet (`droplet_id`, `symbol_bytes`).
    /// Returns `Ok(true)` if newly accepted, `Ok(false)` if duplicate.
    pub fn push_droplet(&mut self, droplet_id: u16, symbol_bytes: &[u8]) -> Result<bool> {
        if self.recovered.is_some() {
            return Ok(false);
        }
        if symbol_bytes.len() < self.symbol_size as usize {
            return Err(FocodeError::Fountain(format!(
                "droplet length {} < expected symbol_size {}",
                symbol_bytes.len(),
                self.symbol_size
            )));
        }
        if !self.seen_droplets.insert(droplet_id) {
            return Ok(false);
        }

        let payload_id = PayloadId::new(0, droplet_id as u32);
        let packet = EncodingPacket::new(
            payload_id,
            symbol_bytes[..self.symbol_size as usize].to_vec(),
        );
        if let Some(full) = self.decoder.decode(packet) {
            if full.len() < 4 {
                return Err(FocodeError::Fountain("decoded buffer too short".into()));
            }
            let payload_len = u32::from_le_bytes([full[0], full[1], full[2], full[3]]) as usize;
            if 4 + payload_len > full.len() {
                return Err(FocodeError::Fountain(format!(
                    "decoded payload length {payload_len} exceeds transfer buffer {}",
                    full.len() - 4
                )));
            }
            self.recovered = Some(full[4..4 + payload_len].to_vec());
        }
        Ok(true)
    }

    pub fn take_result(&self) -> Option<Vec<u8>> {
        self.recovered.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raptorq_midstream_recovery_with_drops() {
        let payload: Vec<u8> = (0..25_000).map(|i| ((i * 73 + 19) % 256) as u8).collect();
        let enc = FountainEncoder::new(&payload, 1200).unwrap();
        let k = enc.source_blocks_k();
        assert!(k >= 20);

        let mut dec = FountainDecoder::new(k, 1200).unwrap();
        // Start mid-stream at droplet_id = 13 and drop every 3rd droplet!
        let mut id = 13u16;
        while !dec.is_complete() && id < 200 {
            if id % 3 != 0 {
                let sym = enc.droplet(id);
                dec.push_droplet(id, &sym).unwrap();
            }
            id += 1;
        }
        assert!(dec.is_complete(), "failed to decode by droplet {id}");
        assert!(
            dec.unique_droplets_received() <= (k as usize) + 3,
            "excessive overhead: received {} for K={}",
            dec.unique_droplets_received(),
            k
        );
        assert_eq!(dec.take_result().unwrap(), payload);
    }
}
