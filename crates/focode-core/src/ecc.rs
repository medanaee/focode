use crate::config::EccLevel;
use crate::error::{FocodeError, Result};
use std::sync::OnceLock;

/// GF(2^8) lookup tables with primitive polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D).
struct Gf256Tables {
    exp: [u8; 512],
    log: [u8; 256],
}

static GF_TABLES: OnceLock<Gf256Tables> = OnceLock::new();

fn gf() -> &'static Gf256Tables {
    GF_TABLES.get_or_init(|| {
        let mut exp = [0u8; 512];
        let mut log = [0u8; 256];
        let mut x: u16 = 1;
        for i in 0..255 {
            exp[i] = x as u8;
            log[x as usize] = i as u8;
            x <<= 1;
            if x & 0x100 != 0 {
                x ^= 0x11d;
            }
        }
        for i in 255..512 {
            exp[i] = exp[i - 255];
        }
        Gf256Tables { exp, log }
    })
}

#[inline]
fn gf_mul(a: u8, b: u8) -> u8 {
    if a == 0 || b == 0 {
        return 0;
    }
    let t = gf();
    t.exp[t.log[a as usize] as usize + t.log[b as usize] as usize]
}

#[inline]
fn gf_div(a: u8, b: u8) -> u8 {
    debug_assert!(b != 0);
    if a == 0 {
        return 0;
    }
    let t = gf();
    let diff = (t.log[a as usize] as i32) - (t.log[b as usize] as i32);
    let idx = if diff < 0 { diff + 255 } else { diff } as usize;
    t.exp[idx]
}

#[inline]
fn gf_pow(a: u8, power: i32) -> u8 {
    if power == 0 {
        return 1;
    }
    if a == 0 {
        return 0;
    }
    let t = gf();
    let log_a = t.log[a as usize] as i32;
    let idx = (log_a * power).rem_euclid(255) as usize;
    t.exp[idx]
}

#[inline]
fn gf_inv(a: u8) -> u8 {
    debug_assert!(a != 0);
    let t = gf();
    t.exp[255 - t.log[a as usize] as usize]
}

fn poly_scale(p: &[u8], x: u8) -> Vec<u8> {
    p.iter().map(|&c| gf_mul(c, x)).collect()
}

fn poly_add(p: &[u8], q: &[u8]) -> Vec<u8> {
    let len = p.len().max(q.len());
    let mut r = vec![0u8; len];
    for i in 0..p.len() {
        r[i + len - p.len()] ^= p[i];
    }
    for i in 0..q.len() {
        r[i + len - q.len()] ^= q[i];
    }
    r
}

fn poly_mul(p: &[u8], q: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; p.len() + q.len() - 1];
    for (j, &qj) in q.iter().enumerate() {
        for (i, &pi) in p.iter().enumerate() {
            r[i + j] ^= gf_mul(pi, qj);
        }
    }
    r
}

fn poly_eval(p: &[u8], x: u8) -> u8 {
    let mut y = p[0];
    for &c in &p[1..] {
        y = gf_mul(y, x) ^ c;
    }
    y
}

/// Reed-Solomon codec over GF(2^8) supporting simultaneous error and erasure correction.
/// Corrects any combination of `e` unknown symbol errors and `s` known erasures
/// satisfying `2*e + s <= nsym`.
#[derive(Debug, Clone)]
pub struct ReedSolomon {
    nsym: usize,
    generator: Vec<u8>,
}

impl ReedSolomon {
    pub fn new(nsym: usize) -> Self {
        assert!(nsym > 0 && nsym < 255, "nsym must be in 1..255");
        let mut g = vec![1u8];
        for i in 0..nsym {
            let root = gf().exp[i];
            g = poly_mul(&g, &[1, root]);
        }
        Self { nsym, generator: g }
    }

    pub fn for_level(level: EccLevel) -> Self {
        Self::new(level.parity_bytes())
    }

    pub fn nsym(&self) -> usize {
        self.nsym
    }

    /// Systematic encoding: returns `data || parity` of length `data.len() + self.nsym`.
    pub fn encode(&self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() + self.nsym > 255 {
            return Err(FocodeError::Ecc(format!(
                "RS block length {} exceeds 255",
                data.len() + self.nsym
            )));
        }
        let mut msg = vec![0u8; data.len() + self.nsym];
        msg[..data.len()].copy_from_slice(data);
        for i in 0..data.len() {
            let coef = msg[i];
            if coef != 0 {
                for j in 1..self.generator.len() {
                    msg[i + j] ^= gf_mul(self.generator[j], coef);
                }
            }
        }
        msg[..data.len()].copy_from_slice(data);
        Ok(msg)
    }

    /// Decode a codeword with optional known erasure positions (0-indexed into `codeword`).
    /// Returns `(corrected_data, num_corrected_symbols)`.
    pub fn decode(&self, codeword: &[u8], erasures: &[usize]) -> Result<(Vec<u8>, usize)> {
        let n = codeword.len();
        if n <= self.nsym || n > 255 {
            return Err(FocodeError::Ecc(format!("invalid RS codeword length {n}")));
        }
        let k = n - self.nsym;

        // Deduplicate and bound-check erasures.
        let mut erase_pos: Vec<usize> = erasures.iter().copied().filter(|&p| p < n).collect();
        erase_pos.sort_unstable();
        erase_pos.dedup();
        if erase_pos.len() > self.nsym {
            return Err(FocodeError::Ecc(format!(
                "too many erasures: {} > {}",
                erase_pos.len(),
                self.nsym
            )));
        }

        let mut msg = codeword.to_vec();
        // Zero out erased positions before syndrome calculation.
        for &p in &erase_pos {
            msg[p] = 0;
        }

        // Compute syndromes S_0 .. S_{nsym-1}.
        let mut synd = vec![0u8; self.nsym + 1]; // synd[0] = 0 padding for standard indexing
        let mut has_error = false;
        for i in 0..self.nsym {
            let val = poly_eval(&msg, gf().exp[i]);
            synd[i + 1] = val;
            if val != 0 {
                has_error = true;
            }
        }
        if !has_error {
            return Ok((msg[..k].to_vec(), 0));
        }

        // Compute Forney syndromes incorporating known erasures.
        let fsynd = self.forney_syndromes(&synd, &erase_pos, n);

        // Find unknown error locator polynomial via Berlekamp-Massey.
        let err_loc = self.find_error_locator(&fsynd, erase_pos.len())?;
        let mut err_loc_rev = err_loc.clone();
        err_loc_rev.reverse();
        let err_pos = self.find_errors(&err_loc_rev, n)?;

        // Combine erasure positions and unknown error positions.
        let mut all_pos = erase_pos;
        for p in err_pos {
            if !all_pos.contains(&p) {
                all_pos.push(p);
            }
        }
        if all_pos.len() > self.nsym {
            return Err(FocodeError::Ecc(
                "combined errors and erasures exceed RS capacity".into(),
            ));
        }

        // Compute magnitudes via Forney algorithm and apply corrections.
        self.correct_errata(&mut msg, &synd, &all_pos)?;

        // Verify all syndromes are now zero.
        for i in 0..self.nsym {
            if poly_eval(&msg, gf().exp[i]) != 0 {
                return Err(FocodeError::Ecc(
                    "RS post-correction syndrome verification failed".into(),
                ));
            }
        }

        Ok((msg[..k].to_vec(), all_pos.len()))
    }

    fn forney_syndromes(&self, synd: &[u8], erase_pos: &[usize], n: usize) -> Vec<u8> {
        let mut fsynd = synd[1..].to_vec();
        for &pos in erase_pos {
            let coef_pos = (n - 1 - pos) as i32;
            let x = gf_pow(2, coef_pos);
            for j in 0..fsynd.len().saturating_sub(1) {
                fsynd[j] = gf_mul(fsynd[j], x) ^ fsynd[j + 1];
            }
        }
        fsynd
    }

    fn find_error_locator(&self, fsynd: &[u8], erase_count: usize) -> Result<Vec<u8>> {
        let mut err_loc = vec![1u8];
        let mut old_loc = vec![1u8];
        let synd_shift = if fsynd.len() > self.nsym {
            fsynd.len() - self.nsym
        } else {
            0
        };

        for i in 0..(self.nsym - erase_count) {
            let k_idx = i + synd_shift;
            let mut delta = fsynd[k_idx];
            for j in 1..err_loc.len() {
                delta ^= gf_mul(err_loc[err_loc.len() - 1 - j], fsynd[k_idx - j]);
            }
            old_loc.push(0);
            if delta != 0 {
                if old_loc.len() > err_loc.len() {
                    let new_loc = poly_scale(&old_loc, delta);
                    old_loc = poly_scale(&err_loc, gf_inv(delta));
                    err_loc = new_loc;
                }
                err_loc = poly_add(&err_loc, &poly_scale(&old_loc, delta));
            }
        }

        // Trim leading zeros.
        while err_loc.len() > 1 && err_loc[0] == 0 {
            err_loc.remove(0);
        }
        let errs = err_loc.len() - 1;
        if errs * 2 + erase_count > self.nsym {
            return Err(FocodeError::Ecc(format!(
                "too many errors to correct: 2*{errs} + {erase_count} > {}",
                self.nsym
            )));
        }
        Ok(err_loc)
    }

    fn find_errors(&self, err_loc_rev: &[u8], n: usize) -> Result<Vec<usize>> {
        let errs = err_loc_rev.len() - 1;
        let mut err_pos = Vec::with_capacity(errs);
        for i in 0..n {
            if poly_eval(err_loc_rev, gf_pow(2, i as i32)) == 0 {
                err_pos.push(n - 1 - i);
            }
        }
        if err_pos.len() != errs {
            return Err(FocodeError::Ecc(format!(
                "Chien search root mismatch: found {}, expected {errs}",
                err_pos.len()
            )));
        }
        Ok(err_pos)
    }

    fn find_errata_locator(&self, e_pos: &[usize]) -> Vec<u8> {
        let mut e_loc = vec![1u8];
        for &p in e_pos {
            e_loc = poly_mul(&e_loc, &poly_add(&[1], &[gf_pow(2, p as i32), 0]));
        }
        e_loc
    }

    fn find_error_evaluator(&self, synd_rev: &[u8], err_loc: &[u8], nsym: usize) -> Vec<u8> {
        let prod = poly_mul(synd_rev, err_loc);
        if prod.len() > nsym {
            prod[prod.len() - nsym..].to_vec()
        } else {
            prod
        }
    }

    fn correct_errata(&self, msg: &mut [u8], synd: &[u8], err_pos: &[usize]) -> Result<()> {
        let n = msg.len();
        let coef_pos: Vec<usize> = err_pos.iter().map(|&p| n - 1 - p).collect();
        let err_loc = self.find_errata_locator(&coef_pos);

        let mut synd_rev = synd[1..].to_vec();
        synd_rev.reverse();
        let err_eval = self.find_error_evaluator(&synd_rev, &err_loc, err_loc.len() - 1);

        let x_vals: Vec<u8> = coef_pos
            .iter()
            .map(|&p| gf_pow(2, p as i32))
            .collect();

        for (i, &xi) in x_vals.iter().enumerate() {
            let xi_inv = gf_inv(xi);

            // Formal derivative of err_loc evaluated at xi_inv.
            let mut err_loc_prime = 1u8;
            for (j, &xj) in x_vals.iter().enumerate() {
                if j != i {
                    err_loc_prime = gf_mul(err_loc_prime, 1 ^ gf_mul(xi_inv, xj));
                }
            }
            if err_loc_prime == 0 {
                return Err(FocodeError::Ecc("zero formal derivative in Forney".into()));
            }

            let y = poly_eval(&err_eval, xi_inv);
            // Generator roots start at alpha^0 = 1 (fcr = 0), so e_i = Omega(X_i^-1) / Lambda'(X_i^-1).
            let magnitude = gf_div(y, err_loc_prime);
            msg[err_pos[i]] ^= magnitude;
        }
        Ok(())
    }
}

/// Fast CRC-16/CCITT-FALSE used for rapid animated frame rejection and header validation.
pub fn crc16_ccitt(data: &[u8]) -> u16 {
    crc16::State::<crc16::CCITT_FALSE>::calculate(data)
}

/// Compute block layout `(num_blocks, total_encoded_bytes)` for a given data length and ECC level.
pub fn rs_encoded_len(data_len: usize, level: EccLevel) -> usize {
    if data_len == 0 {
        return 0;
    }
    let k = level.data_bytes();
    let p = level.parity_bytes();
    let num_blocks = data_len.div_ceil(k);
    data_len + num_blocks * p
}

/// Maximum raw data bytes that fit into `capacity_bytes` after RS encoding at `level`.
pub fn rs_max_data_bytes(capacity_bytes: usize, level: EccLevel) -> usize {
    let k = level.data_bytes();
    let p = level.parity_bytes();
    let n = 255usize;
    let full_blocks = capacity_bytes / n;
    let rem = capacity_bytes % n;
    let extra_data = rem.saturating_sub(p);
    full_blocks * k + extra_data
}

/// Encode a frame payload into RS blocks and interleave bytes Round-Robin across blocks.
pub fn encode_interleaved(data: &[u8], level: EccLevel) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let rs = ReedSolomon::for_level(level);
    let k = level.data_bytes();
    let num_blocks = data.len().div_ceil(k);

    // Split data as evenly as possible across `num_blocks`.
    let base_k = data.len() / num_blocks;
    let extra = data.len() % num_blocks;

    let mut blocks = Vec::with_capacity(num_blocks);
    let mut offset = 0;
    for b in 0..num_blocks {
        let len = base_k + usize::from(b < extra);
        let cw = rs.encode(&data[offset..offset + len])?;
        offset += len;
        blocks.push(cw);
    }

    // Round-Robin byte interleaving across RS blocks.
    let max_len = blocks.iter().map(Vec::len).max().unwrap_or(0);
    let total_len: usize = blocks.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(total_len);
    for col in 0..max_len {
        for blk in &blocks {
            if col < blk.len() {
                out.push(blk[col]);
            }
        }
    }
    Ok(out)
}

/// Result of decoding an interleaved RS frame.
#[derive(Debug, Clone)]
pub struct RsDecodeStats {
    pub data: Vec<u8>,
    pub total_corrected: usize,
    pub erasures_used: usize,
}

/// De-interleave bytes and decode each RS block using byte-level confidence scores
/// to mark low-confidence bytes as erasures (capped at `parity_bytes - 2` per block).
pub fn decode_interleaved(
    interleaved: &[u8],
    byte_confidence: &[f32],
    erasure_threshold: f32,
    expected_data_len: usize,
    level: EccLevel,
) -> Result<RsDecodeStats> {
    if expected_data_len == 0 {
        return Ok(RsDecodeStats {
            data: Vec::new(),
            total_corrected: 0,
            erasures_used: 0,
        });
    }
    let rs = ReedSolomon::for_level(level);
    let k = level.data_bytes();
    let p = level.parity_bytes();
    let num_blocks = expected_data_len.div_ceil(k);
    let expected_total = expected_data_len + num_blocks * p;
    if interleaved.len() < expected_total {
        return Err(FocodeError::Ecc(format!(
            "interleaved buffer too short: {} < {}",
            interleaved.len(),
            expected_total
        )));
    }

    let base_k = expected_data_len / num_blocks;
    let extra = expected_data_len % num_blocks;
    let block_lens: Vec<usize> = (0..num_blocks)
        .map(|b| base_k + usize::from(b < extra) + p)
        .collect();
    let max_len = block_lens.iter().copied().max().unwrap_or(0);

    let mut blocks: Vec<Vec<u8>> = block_lens.iter().map(|&l| Vec::with_capacity(l)).collect();
    let mut confs: Vec<Vec<f32>> = block_lens.iter().map(|&l| Vec::with_capacity(l)).collect();

    let mut idx = 0;
    for col in 0..max_len {
        for b in 0..num_blocks {
            if col < block_lens[b] {
                blocks[b].push(interleaved[idx]);
                let c = byte_confidence.get(idx).copied().unwrap_or(1.0);
                confs[b].push(c);
                idx += 1;
            }
        }
    }

    // Cap erasures at `p - 8` (minimum 4 unknown-error checks) to prevent RS miscorrection;
    // animated frames also verify frame_crc16 and static frames verify CRC32.
    let max_erasures = p.saturating_sub(8);
    let mut out = Vec::with_capacity(expected_data_len);
    let mut total_corrected = 0usize;
    let mut total_erasures = 0usize;

    for b in 0..num_blocks {
        // ALWAYS try 0 erasures first: zero miscorrection risk and zero overhead on clean blocks!
        if let Ok((decoded, corrected)) = rs.decode(&blocks[b], &[]) {
            total_corrected += corrected;
            out.extend_from_slice(&decoded);
            continue;
        }

        // Per-block Generalized Minimum Distance (GMD) erasure sweep:
        // sort all byte positions by confidence ascending (lowest confidence first)
        // and try progressively erasing the least-confident bytes.
        let mut ranked: Vec<(usize, f32)> = confs[b]
            .iter()
            .enumerate()
            .map(|(i, &c)| (i, c))
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        let limit = ranked.len().min(max_erasures);
        let ranked_pos: Vec<usize> = ranked[..limit].iter().map(|&(i, _)| i).collect();

        let zero_cnt = ranked[..limit].iter().take_while(|&&(_, c)| c <= 0.0).count();
        let thresh_cnt = ranked[..limit]
            .iter()
            .take_while(|&&(_, c)| c < erasure_threshold)
            .count();

        let mut try_counts: Vec<usize> = Vec::with_capacity(14);
        if zero_cnt > 0 {
            try_counts.push(zero_cnt);
        }
        if thresh_cnt > 0 && !try_counts.contains(&thresh_cnt) {
            try_counts.push(thresh_cnt);
        }
        let mut step_e = 4usize;
        while step_e <= limit {
            if !try_counts.contains(&step_e) {
                try_counts.push(step_e);
            }
            step_e += 4;
        }
        if limit > 0 && !try_counts.contains(&limit) {
            try_counts.push(limit);
        }

        let mut decoded_res = None;
        let mut used_erasures = 0usize;
        for &cnt in &try_counts {
            if let Ok(res) = rs.decode(&blocks[b], &ranked_pos[..cnt]) {
                decoded_res = Some(res);
                used_erasures = cnt;
                break;
            }
        }
        let (decoded, corrected) = decoded_res.ok_or_else(|| {
            FocodeError::Ecc(format!("RS block {b}/{num_blocks} uncorrectable"))
        })?;
        total_erasures += used_erasures;
        total_corrected += corrected;
        out.extend_from_slice(&decoded);
    }

    Ok(RsDecodeStats {
        data: out,
        total_corrected,
        erasures_used: total_erasures,
    })
}

/// Diagnostic helper: evaluate ALL RS blocks without stopping at the first failure.
/// Returns `(blocks_ok, blocks_total, total_corrected, total_erasures, pct_low_conf)`.
pub fn diagnose_interleaved_blocks(
    interleaved: &[u8],
    byte_confidence: &[f32],
    erasure_threshold: f32,
    expected_data_len: usize,
    level: EccLevel,
) -> (usize, usize, usize, usize, f32) {
    if expected_data_len == 0 {
        return (0, 0, 0, 0, 0.0);
    }
    let rs = ReedSolomon::for_level(level);
    let k = level.data_bytes();
    let p = level.parity_bytes();
    let num_blocks = expected_data_len.div_ceil(k);
    let expected_total = expected_data_len + num_blocks * p;
    if interleaved.len() < expected_total {
        return (0, num_blocks, 0, 0, 100.0);
    }

    let base_k = expected_data_len / num_blocks;
    let extra = expected_data_len % num_blocks;
    let block_lens: Vec<usize> = (0..num_blocks)
        .map(|b| base_k + usize::from(b < extra) + p)
        .collect();
    let max_len = block_lens.iter().copied().max().unwrap_or(0);

    let mut blocks: Vec<Vec<u8>> = block_lens.iter().map(|&l| Vec::with_capacity(l)).collect();
    let mut confs: Vec<Vec<f32>> = block_lens.iter().map(|&l| Vec::with_capacity(l)).collect();

    let mut idx = 0;
    let mut low_conf_bytes = 0usize;
    for col in 0..max_len {
        for b in 0..num_blocks {
            if col < block_lens[b] {
                blocks[b].push(interleaved[idx]);
                let c = byte_confidence.get(idx).copied().unwrap_or(1.0);
                if c < erasure_threshold {
                    low_conf_bytes += 1;
                }
                confs[b].push(c);
                idx += 1;
            }
        }
    }

    let max_erasures = p.saturating_sub(4);
    let mut blocks_ok = 0usize;
    let mut total_corrected = 0usize;
    let mut total_erasures = 0usize;

    for b in 0..num_blocks {
        if let Ok((_, corrected)) = rs.decode(&blocks[b], &[]) {
            blocks_ok += 1;
            total_corrected += corrected;
            continue;
        }
        let mut ranked: Vec<(usize, f32)> = confs[b]
            .iter()
            .enumerate()
            .map(|(i, &c)| (i, c))
            .collect();
        ranked.sort_by(|a, b| a.1.total_cmp(&b.1));
        let limit = ranked.len().min(max_erasures);
        let ranked_pos: Vec<usize> = ranked[..limit].iter().map(|&(i, _)| i).collect();

        let zero_cnt = ranked[..limit].iter().take_while(|&&(_, c)| c <= 0.0).count();
        let thresh_cnt = ranked[..limit]
            .iter()
            .take_while(|&&(_, c)| c < erasure_threshold)
            .count();

        let mut try_counts: Vec<usize> = Vec::with_capacity(14);
        if thresh_cnt > 0 {
            try_counts.push(thresh_cnt);
        }
        if zero_cnt > 0 && !try_counts.contains(&zero_cnt) {
            try_counts.push(zero_cnt);
        }
        let mut step_e = 4usize;
        while step_e <= limit {
            if !try_counts.contains(&step_e) {
                try_counts.push(step_e);
            }
            step_e += 4;
        }
        if limit > 0 && !try_counts.contains(&limit) {
            try_counts.push(limit);
        }

        for &cnt in &try_counts {
            if let Ok((_, corrected)) = rs.decode(&blocks[b], &ranked_pos[..cnt]) {
                blocks_ok += 1;
                total_erasures += cnt;
                total_corrected += corrected;
                break;
            }
        }
    }

    let pct_low = if idx > 0 {
        (low_conf_bytes as f32 * 100.0) / idx as f32
    } else {
        0.0
    };
    (blocks_ok, num_blocks, total_corrected, total_erasures, pct_low)
}

/// Deterministic SplitMix64 PRNG used for 2D spatial permutation and bit scrambling.
#[derive(Debug, Clone)]
pub struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    #[inline]
    pub fn next_byte(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }
}

/// Generate a deterministic spatial permutation of `0..num_cells` for 2D spatial interleaving.
pub fn spatial_permutation(num_cells: usize, grid_size: u16, frame_id: u32) -> Vec<usize> {
    let seed = 0xF0C0_DE2D_u64
        ^ ((grid_size as u64) << 32)
        ^ (frame_id as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut rng = SplitMix64::new(seed);
    let mut perm: Vec<usize> = (0..num_cells).collect();
    for i in (1..num_cells).rev() {
        // Compute modulo in u64 BEFORE casting to usize so 32-bit WASM and 64-bit native
        // produce 100% identical spatial permutations!
        let j = (rng.next_u64() % ((i + 1) as u64)) as usize;
        perm.swap(i, j);
    }
    perm
}

/// XOR a byte stream with a deterministic SplitMix64 keystream keyed by `frame_id`.
pub fn scramble_bytes(data: &mut [u8], frame_id: u32) {
    let seed = 0x5C8A_B1E5_CAFE_BABEu64 ^ (frame_id as u64).wrapping_mul(0xD6E8_FEB8_6659_FD93);
    let mut rng = SplitMix64::new(seed);
    for chunk in data.chunks_mut(8) {
        let mask = rng.next_u64().to_le_bytes();
        for (b, &m) in chunk.iter_mut().zip(mask.iter()) {
            *b ^= m;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rs_errors_and_erasures_full_capacity() {
        let rs = ReedSolomon::new(32); // RS(255, 223)
        let data: Vec<u8> = (0..223).map(|i| (i * 37 + 13) as u8).collect();
        let cw = rs.encode(&data).unwrap();

        // 16 unknown errors (maximum without erasures)
        let mut corrupted = cw.clone();
        for i in 0..16 {
            corrupted[i * 15] ^= 0x5A;
        }
        let (decoded, count) = rs.decode(&corrupted, &[]).unwrap();
        assert_eq!(decoded, data);
        assert_eq!(count, 16);

        // 20 known erasures + 6 unknown errors: 2*6 + 20 = 32 <= 32!
        let mut corrupted2 = cw.clone();
        let erasures: Vec<usize> = (0..20).map(|i| i * 10).collect();
        for &p in &erasures {
            corrupted2[p] ^= 0xFF;
        }
        for i in 0..6 {
            corrupted2[i * 10 + 3] ^= 0xA5;
        }
        let (decoded2, _) = rs.decode(&corrupted2, &erasures).unwrap();
        assert_eq!(decoded2, data);
    }

    #[test]
    fn rs_header_24_8() {
        let rs = ReedSolomon::new(16); // RS(24, 8)
        let hdr = [0x12, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0];
        let mut cw = rs.encode(&hdr).unwrap();
        assert_eq!(cw.len(), 24);
        // Corrupt 8 bytes out of 24!
        for i in 0..8 {
            cw[i * 3] ^= 0x77;
        }
        let (decoded, _) = rs.decode(&cw, &[]).unwrap();
        assert_eq!(decoded, hdr);
    }

    #[test]
    fn interleaved_roundtrip_with_burst_damage() {
        let data: Vec<u8> = (0..1500).map(|i| ((i * 19 + 7) % 256) as u8).collect();
        let mut enc = encode_interleaved(&data, EccLevel::Medium).unwrap();
        let mut conf = vec![0.9f32; enc.len()];
        // Simulate a contiguous 320-byte glare burst (~40 bytes/block > 32 unknown-error limit) marked as low confidence.
        for i in 200..520 {
            enc[i] ^= 0xFF;
            conf[i] = 0.05;
        }
        let res = decode_interleaved(&enc, &conf, 0.12, data.len(), EccLevel::Medium).unwrap();
        assert_eq!(res.data, data);
        assert!(res.erasures_used > 0);
    }
}
