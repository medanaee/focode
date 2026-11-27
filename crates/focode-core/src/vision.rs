use crate::compression::decompress_and_verify;
use crate::config::{AspectRatio, EccLevel, OperatingMode, PaletteMode, PayloadKind};
use crate::ecc::{
    crc16_ccitt, decode_interleaved, rs_encoded_len, scramble_bytes, spatial_permutation,
};
use crate::error::{FocodeError, Result};
use crate::fountain::FountainDecoder;
use crate::layout::{FrameHeader, FrameLayout, HEADER_H, HEADER_W, HEADER_X, HEADER_Y};
use crate::packing::unpack;
use image::RgbImage;
use nalgebra::{Matrix3, SMatrix, Vector3};
use serde::{Deserialize, Serialize};

/// Erasure confidence threshold: cells with margin below 0.12 are marked as RS erasures.
pub const ERASURE_CONF_THRESHOLD: f32 = 0.12;

/// Diagnostics returned from decoding a single frame.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FrameDecodeMetrics {
    pub mode: OperatingMode,
    pub grid_size: u16,
    pub ecc_level: EccLevel,
    pub rs_symbols_corrected: usize,
    pub erasures_used: usize,
    pub raw_bytes_checked: usize,
    pub estimated_ber: f64,
}

/// Output of `decode_single_frame` for static codes.
#[derive(Debug, Clone)]
pub struct StaticDecodeResult {
    pub payload: Vec<u8>,
    pub header: FrameHeader,
    pub metrics: FrameDecodeMetrics,
}

/// Live progress reported by `StreamDecoderSession::push_frame`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionProgress {
    pub mode: Option<OperatingMode>,
    pub grid_size: Option<u16>,
    pub frames_processed: usize,
    pub frames_accepted: usize,
    pub frames_rejected: usize,
    pub unique_droplets: usize,
    pub required_blocks_k: usize,
    pub progress_pct: f32,
    pub last_droplet_id: Option<u16>,
    pub last_rs_corrected: usize,
    pub last_erasures_used: usize,
    pub total_rs_corrected: usize,
    pub total_erasures_used: usize,
    pub total_raw_bytes_checked: usize,
    pub completed: bool,
    pub last_error: Option<String>,
}

/// Cached stream geometry hints so subsequent animated frames skip expensive k1/N sweeps.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct StreamDecodeHint {
    pub grid_size: u16,
    pub aspect: AspectRatio,
    pub lens_k1: f64,
}

/// Output of stateless single-frame animated droplet decoding (used by multi-worker pools).
#[derive(Debug, Clone)]
pub struct DecodedDroplet {
    pub header: FrameHeader,
    pub symbol_bytes: Vec<u8>,
    pub metrics: FrameDecodeMetrics,
    pub used_k1: f64,
}

/// Stateful streaming decoder for animated Fountain-coded frames (`MONO_ANIMATED` / `COLOR_ANIMATED`).
pub struct StreamDecoderSession {
    dictionary: Option<Vec<u8>>,
    header_template: Option<FrameHeader>,
    layout: Option<FrameLayout>,
    fountain: Option<FountainDecoder>,
    hint: Option<StreamDecodeHint>,
    frames_processed: usize,
    frames_accepted: usize,
    frames_rejected: usize,
    total_rs_corrected: usize,
    total_erasures_used: usize,
    total_raw_bytes_checked: usize,
    finished_payload: Option<Vec<u8>>,
}

impl StreamDecoderSession {
    pub fn new(dictionary: Option<Vec<u8>>) -> Self {
        Self {
            dictionary,
            header_template: None,
            layout: None,
            fountain: None,
            hint: None,
            frames_processed: 0,
            frames_accepted: 0,
            frames_rejected: 0,
            total_rs_corrected: 0,
            total_erasures_used: 0,
            total_raw_bytes_checked: 0,
            finished_payload: None,
        }
    }

    pub fn push_frame(&mut self, img: &RgbImage) -> SessionProgress {
        self.frames_processed += 1;

        if self.finished_payload.is_some() {
            return self.build_progress(None, 0, 0, None);
        }

        match decode_raw_frame_with_hint(img, self.hint) {
            Ok((header, frame_bytes, metrics, used_k1)) => {
                self.hint = Some(StreamDecodeHint {
                    grid_size: header.grid_size,
                    aspect: header.aspect(),
                    lens_k1: used_k1,
                });
                self.ingest_decoded_frame(header, &frame_bytes, metrics)
            }
            Err(e) => {
                self.frames_rejected += 1;
                self.build_progress(None, 0, 0, Some(e.to_string()))
            }
        }
    }

    /// Push a droplet that was already decoded on a background worker thread.
    pub fn push_predecoded_droplet(&mut self, droplet: &DecodedDroplet) -> SessionProgress {
        self.frames_processed += 1;
        if self.finished_payload.is_some() {
            return self.build_progress(None, 0, 0, None);
        }
        self.hint = Some(StreamDecodeHint {
            grid_size: droplet.header.grid_size,
            aspect: droplet.header.aspect(),
            lens_k1: droplet.used_k1,
        });
        self.ingest_validated_symbol(droplet.header, &droplet.symbol_bytes, &droplet.metrics)
    }

    fn ingest_decoded_frame(
        &mut self,
        header: FrameHeader,
        frame_bytes: &[u8],
        metrics: FrameDecodeMetrics,
    ) -> SessionProgress {
        if !header.is_animated {
            self.frames_rejected += 1;
            return self.build_progress(
                None,
                metrics.rs_symbols_corrected,
                metrics.erasures_used,
                Some("received static frame in animated session".into()),
            );
        }

        if frame_bytes.len() < 4 {
            self.frames_rejected += 1;
            return self.build_progress(
                None,
                metrics.rs_symbols_corrected,
                metrics.erasures_used,
                Some("animated frame payload too short".into()),
            );
        }
        let sym_len = frame_bytes.len() - 2;
        let sym = &frame_bytes[..sym_len];
        let expected_crc = u16::from_le_bytes([frame_bytes[sym_len], frame_bytes[sym_len + 1]]);
        let actual_crc = crc16_ccitt(sym);
        if expected_crc != actual_crc {
            self.frames_rejected += 1;
            return self.build_progress(
                None,
                metrics.rs_symbols_corrected,
                metrics.erasures_used,
                Some(format!(
                    "frame CRC-16 mismatch (rolling shutter/ghosting): 0x{expected_crc:04x} != 0x{actual_crc:04x}"
                )),
            );
        }

        self.ingest_validated_symbol(header, sym, &metrics)
    }

    fn ingest_validated_symbol(
        &mut self,
        header: FrameHeader,
        sym: &[u8],
        metrics: &FrameDecodeMetrics,
    ) -> SessionProgress {
        // Initialize Fountain decoder on first valid frame.
        if self.fountain.is_none() {
            let layout = FrameLayout::build_with_options(
                header.grid_size,
                header.palette(),
                header.aspect(),
            );
            let sym_cap = if header.is_trisquare() {
                crate::trisquare::trisquare_animated_symbol_capacity(&layout, header.ecc_level)
            } else {
                layout.animated_symbol_capacity(header.ecc_level)
            };
            match FountainDecoder::new(header.source_blocks_k(), sym_cap) {
                Ok(dec) => {
                    self.header_template = Some(header);
                    self.layout = Some(layout);
                    self.fountain = Some(dec);
                }
                Err(e) => {
                    self.frames_rejected += 1;
                    return self.build_progress(None, 0, 0, Some(e.to_string()));
                }
            }
        }

        // Verify stream consistency.
        let tmpl = self.header_template.unwrap();
        if header.grid_size != tmpl.grid_size
            || header.palette() != tmpl.palette()
            || header.aspect() != tmpl.aspect()
            || header.source_blocks_k() != tmpl.source_blocks_k()
        {
            self.frames_rejected += 1;
            return self.build_progress(
                None,
                metrics.rs_symbols_corrected,
                metrics.erasures_used,
                Some("stream header mismatch".into()),
            );
        }

        self.frames_accepted += 1;
        self.total_rs_corrected += metrics.rs_symbols_corrected;
        self.total_erasures_used += metrics.erasures_used;
        self.total_raw_bytes_checked += metrics.raw_bytes_checked;

        let droplet_id = header.droplet_id();
        if let Some(fountain) = self.fountain.as_mut() {
            if let Err(e) = fountain.push_droplet(droplet_id, sym) {
                return self.build_progress(
                    Some(droplet_id),
                    metrics.rs_symbols_corrected,
                    metrics.erasures_used,
                    Some(e.to_string()),
                );
            }
            if let Some(compressed_with_crc) = fountain.take_result() {
                match finalize_payload(
                    &compressed_with_crc,
                    tmpl.compressed,
                    tmpl.payload_kind(),
                    self.dictionary.as_deref(),
                ) {
                    Ok(payload) => {
                        self.finished_payload = Some(payload);
                    }
                    Err(e) => {
                        return self.build_progress(
                            Some(droplet_id),
                            metrics.rs_symbols_corrected,
                            metrics.erasures_used,
                            Some(e.to_string()),
                        );
                    }
                }
            }
        }

        self.build_progress(
            Some(droplet_id),
            metrics.rs_symbols_corrected,
            metrics.erasures_used,
            None,
        )
    }

    pub fn try_finish(&self) -> Option<Vec<u8>> {
        self.finished_payload.clone()
    }

    pub fn header(&self) -> Option<FrameHeader> {
        self.header_template
    }

    fn build_progress(
        &self,
        last_droplet_id: Option<u16>,
        last_rs_corrected: usize,
        last_erasures_used: usize,
        last_error: Option<String>,
    ) -> SessionProgress {
        let (unique, k) = match &self.fountain {
            Some(f) => (f.unique_droplets_received(), f.source_blocks_k() as usize),
            None => (0, 0),
        };
        let progress_pct = if self.finished_payload.is_some() {
            100.0
        } else if k > 0 {
            ((unique as f32 / k as f32) * 100.0).min(99.9)
        } else {
            0.0
        };
        SessionProgress {
            mode: self.header_template.map(|h| h.mode()),
            grid_size: self.header_template.map(|h| h.grid_size),
            frames_processed: self.frames_processed,
            frames_accepted: self.frames_accepted,
            frames_rejected: self.frames_rejected,
            unique_droplets: unique,
            required_blocks_k: k,
            progress_pct,
            last_droplet_id,
            last_rs_corrected,
            last_erasures_used,
            total_rs_corrected: self.total_rs_corrected,
            total_erasures_used: self.total_erasures_used,
            total_raw_bytes_checked: self.total_raw_bytes_checked,
            completed: self.finished_payload.is_some(),
            last_error,
        }
    }
}

/// Stateless decode of a single animated droplet frame (validates RS + frame_crc16)
/// so multiple worker threads can decode frames in parallel before feeding `StreamDecoderSession`.
pub fn decode_animated_droplet(
    img: &RgbImage,
    hint: Option<StreamDecodeHint>,
) -> Result<DecodedDroplet> {
    let (header, frame_bytes, metrics, used_k1) = decode_raw_frame_with_hint(img, hint)?;
    if !header.is_animated {
        return Err(FocodeError::Vision(
            "received static frame in animated droplet decoder".into(),
        ));
    }
    if frame_bytes.len() < 4 {
        return Err(FocodeError::Vision("animated frame payload too short".into()));
    }
    let sym_len = frame_bytes.len() - 2;
    let sym = &frame_bytes[..sym_len];
    let expected_crc = u16::from_le_bytes([frame_bytes[sym_len], frame_bytes[sym_len + 1]]);
    let actual_crc = crc16_ccitt(sym);
    if expected_crc != actual_crc {
        return Err(FocodeError::FrameCrcMismatch {
            expected: expected_crc,
            actual: actual_crc,
        });
    }
    Ok(DecodedDroplet {
        header,
        symbol_bytes: sym.to_vec(),
        metrics,
        used_k1,
    })
}

/// Decode a single static optical code image (`MONO_STATIC` or `COLOR_STATIC`).
pub fn decode_single_frame(
    img: &RgbImage,
    dictionary: Option<&[u8]>,
) -> Result<StaticDecodeResult> {
    let (header, frame_bytes, metrics) = decode_raw_frame(img)?;
    if header.is_animated {
        return Err(FocodeError::Vision(
            "decoded an animated frame; use StreamDecoderSession for animated streams".into(),
        ));
    }
    let payload = finalize_payload(
        &frame_bytes,
        header.compressed,
        header.payload_kind(),
        dictionary,
    )?;
    Ok(StaticDecodeResult {
        payload,
        header,
        metrics,
    })
}

fn finalize_payload(
    compressed_with_crc: &[u8],
    compressed: bool,
    kind: PayloadKind,
    dictionary: Option<&[u8]>,
) -> Result<Vec<u8>> {
    let packed = decompress_and_verify(compressed_with_crc, compressed, dictionary)?;
    unpack(&packed, kind)
}

// ============================================================================
// Internal Vision Pipeline
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct Pt {
    x: f64,
    y: f64,
}

impl Pt {
    fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
    fn dist(self, o: Self) -> f64 {
        ((self.x - o.x).powi(2) + (self.y - o.y).powi(2)).sqrt()
    }
}

struct GrayImage {
    w: usize,
    h: usize,
    data: Vec<f32>,
}

impl GrayImage {
    fn from_rgb(img: &RgbImage) -> Self {
        let w = img.width() as usize;
        let h = img.height() as usize;
        let mut data = Vec::with_capacity(w * h);
        for p in img.pixels() {
            let y = 0.299 * p[0] as f32 + 0.587 * p[1] as f32 + 0.114 * p[2] as f32;
            data.push(y);
        }
        Self { w, h, data }
    }

    #[inline]
    fn sample_bilinear(&self, x: f64, y: f64) -> f32 {
        let x = x.clamp(0.0, (self.w - 1) as f64);
        let y = y.clamp(0.0, (self.h - 1) as f64);
        let x0 = x.floor() as usize;
        let y0 = y.floor() as usize;
        let x1 = (x0 + 1).min(self.w - 1);
        let y1 = (y0 + 1).min(self.h - 1);
        let fx = (x - x0 as f64) as f32;
        let fy = (y - y0 as f64) as f32;

        let v00 = self.data[y0 * self.w + x0];
        let v10 = self.data[y0 * self.w + x1];
        let v01 = self.data[y1 * self.w + x0];
        let v11 = self.data[y1 * self.w + x1];

        let top = v00 + (v10 - v00) * fx;
        let bot = v01 + (v11 - v01) * fx;
        top + (bot - top) * fy
    }
}

#[inline]
fn sample_rgb_bilinear(img: &RgbImage, x: f64, y: f64) -> [f32; 3] {
    let w = img.width() as usize;
    let h = img.height() as usize;
    let x = x.clamp(0.0, (w - 1) as f64);
    let y = y.clamp(0.0, (h - 1) as f64);
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(img.width() - 1);
    let y1 = (y0 + 1).min(img.height() - 1);
    let fx = (x - x0 as f64) as f32;
    let fy = (y - y0 as f64) as f32;

    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;

    let mut out = [0f32; 3];
    for c in 0..3 {
        let top = p00[c] as f32 + (p10[c] as f32 - p00[c] as f32) * fx;
        let bot = p01[c] as f32 + (p11[c] as f32 - p01[c] as f32) * fx;
        out[c] = (top + (bot - top) * fy) / 255.0;
    }
    out
}

/// Adaptive thresholding via 2D summed-area table (Bradley-Roth).
fn adaptive_threshold(gray: &GrayImage) -> Vec<bool> {
    let w = gray.w;
    let h = gray.h;
    let mut integral = vec![0f64; (w + 1) * (h + 1)];
    for y in 0..h {
        let mut row_sum = 0f64;
        for x in 0..w {
            row_sum += gray.data[y * w + x] as f64;
            integral[(y + 1) * (w + 1) + (x + 1)] = integral[y * (w + 1) + (x + 1)] + row_sum;
        }
    }

    let radius = (w.min(h) / 16).clamp(12, 64);
    let mut is_black = vec![false; w * h];
    for y in 0..h {
        let y0 = y.saturating_sub(radius);
        let y1 = (y + radius + 1).min(h);
        for x in 0..w {
            let x0 = x.saturating_sub(radius);
            let x1 = (x + radius + 1).min(w);
            let area = ((x1 - x0) * (y1 - y0)) as f64;
            let sum = integral[y1 * (w + 1) + x1]
                - integral[y0 * (w + 1) + x1]
                - integral[y1 * (w + 1) + x0]
                + integral[y0 * (w + 1) + x0];
            let mean = sum / area;
            let v = gray.data[y * w + x] as f64;
            is_black[y * w + x] = v < mean * 0.88 && v < 220.0;
        }
    }
    is_black
}

#[derive(Debug, Clone)]
struct FinderCluster {
    cx: f64,
    cy: f64,
    module_size: f64,
    votes: usize,
}

fn check_ratio_11311(counts: &[usize; 5]) -> Option<f64> {
    let total: usize = counts.iter().sum();
    if total < 7 {
        return None;
    }
    let unit = total as f64 / 7.0;
    let max_var = unit * 0.55;
    if (counts[0] as f64 - unit).abs() < max_var
        && (counts[1] as f64 - unit).abs() < max_var
        && (counts[2] as f64 - 3.0 * unit).abs() < 3.0 * max_var
        && (counts[3] as f64 - unit).abs() < max_var
        && (counts[4] as f64 - unit).abs() < max_var
    {
        Some(unit)
    } else {
        None
    }
}

fn check_vertical_11311(bin: &[bool], w: usize, h: usize, cx: usize, cy: usize, est_unit: f64) -> Option<(f64, f64)> {
    if !bin[cy * w + cx] {
        return None;
    }
    // Walk up from (cx, cy) through center black, upper white, upper black.
    let mut y = cy as i32;
    let mut c2_up = 0usize;
    while y >= 0 && bin[y as usize * w + cx] {
        c2_up += 1;
        y -= 1;
    }
    if y < 0 {
        return None;
    }
    let mut c1 = 0usize;
    while y >= 0 && !bin[y as usize * w + cx] {
        c1 += 1;
        y -= 1;
    }
    if y < 0 || c1 == 0 {
        return None;
    }
    let mut c0 = 0usize;
    while y >= 0 && bin[y as usize * w + cx] {
        c0 += 1;
        y -= 1;
    }
    if c0 == 0 {
        return None;
    }

    // Walk down from (cx, cy + 1) through center black, lower white, lower black.
    let mut y = cy as i32 + 1;
    let mut c2_dn = 0usize;
    while (y as usize) < h && bin[y as usize * w + cx] {
        c2_dn += 1;
        y += 1;
    }
    if (y as usize) >= h {
        return None;
    }
    let mut c3 = 0usize;
    while (y as usize) < h && !bin[y as usize * w + cx] {
        c3 += 1;
        y += 1;
    }
    if (y as usize) >= h || c3 == 0 {
        return None;
    }
    let mut c4 = 0usize;
    while (y as usize) < h && bin[y as usize * w + cx] {
        c4 += 1;
        y += 1;
    }
    if c4 == 0 {
        return None;
    }

    let counts = [c0, c1, c2_up + c2_dn, c3, c4];
    let v_unit = check_ratio_11311(&counts)?;
    if (v_unit - est_unit).abs() > est_unit.max(v_unit) * 0.45 {
        return None;
    }
    let center_y = (y as f64) - (c4 + c3) as f64 - (counts[2] as f64) * 0.5;
    Some((center_y, 0.5 * (est_unit + v_unit)))
}

/// Tiled mid-range `(min + max) / 2` binarizer designed as a fallback for dark-background codes
/// (such as Neon Glyph) where Bradley-Roth's local mean is skewed down by the black background.
fn midrange_dark_threshold(gray: &GrayImage) -> Vec<bool> {
    let w = gray.w;
    let h = gray.h;
    let tile = (w.min(h) / 10).clamp(32, 128);
    let tx_cnt = w.div_ceil(tile);
    let ty_cnt = h.div_ceil(tile);
    let mut tile_mid = vec![128.0f32; tx_cnt * ty_cnt];

    for ty in 0..ty_cnt {
        let y0 = ty * tile;
        let y1 = (y0 + tile).min(h);
        for tx in 0..tx_cnt {
            let x0 = tx * tile;
            let x1 = (x0 + tile).min(w);
            let mut mn = 255.0f32;
            let mut mx = 0.0f32;
            for y in (y0..y1).step_by(2) {
                let row = y * w;
                for x in (x0..x1).step_by(2) {
                    let v = gray.data[row + x];
                    if v < mn {
                        mn = v;
                    }
                    if v > mx {
                        mx = v;
                    }
                }
            }
            tile_mid[ty * tx_cnt + tx] = if mx - mn > 25.0 {
                0.5 * (mn + mx)
            } else {
                128.0
            };
        }
    }

    let mut out = vec![false; w * h];
    for y in 0..h {
        let ty = (y / tile).min(ty_cnt - 1);
        let row = y * w;
        for x in 0..w {
            let tx = (x / tile).min(tx_cnt - 1);
            out[row + x] = gray.data[row + x] < tile_mid[ty * tx_cnt + tx];
        }
    }
    out
}

fn scan_finder_clusters(bin: &[bool], w: usize, h: usize) -> Vec<FinderCluster> {
    let mut clusters: Vec<FinderCluster> = Vec::new();
    let row_step = if h > 900 { 2 } else { 1 };

    for y in (0..h).step_by(row_step) {
        let mut counts = [0usize; 5];
        let mut state = 0usize;
        for x in 0..w {
            let black = bin[y * w + x];
            if black {
                if state % 2 == 1 {
                    state += 1;
                }
                counts[state] += 1;
            } else if state % 2 == 0 {
                if state == 4 {
                    if let Some(h_unit) = check_ratio_11311(&counts) {
                        let cx =
                            (x as f64) - (counts[4] + counts[3]) as f64 - (counts[2] as f64) * 0.5;
                        let cx_u = cx.round().clamp(0.0, (w - 1) as f64) as usize;
                        if let Some((cy, unit)) = check_vertical_11311(bin, w, h, cx_u, y, h_unit) {
                            let mut merged = false;
                            for cl in &mut clusters {
                                let thresh = (cl.module_size * 2.5).max(8.0);
                                if (cl.cx - cx).abs() < thresh && (cl.cy - cy).abs() < thresh {
                                    let n = cl.votes as f64;
                                    cl.cx = (cl.cx * n + cx) / (n + 1.0);
                                    cl.cy = (cl.cy * n + cy) / (n + 1.0);
                                    cl.module_size = (cl.module_size * n + unit) / (n + 1.0);
                                    cl.votes += 1;
                                    merged = true;
                                    break;
                                }
                            }
                            if !merged {
                                clusters.push(FinderCluster {
                                    cx,
                                    cy,
                                    module_size: unit,
                                    votes: 1,
                                });
                            }
                        }
                    }
                    counts[0] = counts[2];
                    counts[1] = counts[3];
                    counts[2] = counts[4];
                    counts[3] = 1;
                    counts[4] = 0;
                    state = 3;
                } else {
                    state += 1;
                    counts[state] += 1;
                }
            } else {
                counts[state] += 1;
            }
        }
    }

    clusters.retain(|c| c.votes >= 2);
    clusters.sort_by(|a, b| b.votes.cmp(&a.votes));
    clusters
}

/// Detect the 3 standard 1:1:3:1:1 finders (TL, TR, BL) and locate the distinct 4th BR finder.
fn detect_four_corners(gray: &GrayImage) -> Result<([Pt; 4], f64)> {
    let w = gray.w;
    let h = gray.h;
    let bin = adaptive_threshold(gray);
    let mut clusters = scan_finder_clusters(&bin, w, h);

    // Filter out false interior clusters using the actual 7x7 1:1:3:1:1 grayscale template score.
    // Genuine corner finders score >> 50; random data-cell coincidences score near 0.
    let score_cluster = |cl: &FinderCluster| -> f64 {
        score_finder_template(gray, cl.cx, cl.cy, cl.module_size, false)
    };
    clusters.retain(|cl| score_cluster(cl) >= 40.0);

    // Fallback for dark-background codes (Dark Anti-Bloom / TriSquare on OLED/LCD with dark bezel):
    // If Bradley-Roth found fewer than 3 high-contrast 7x7 finders (score >= 100), merge clusters
    // from tiled mid-range threshold so dark-bezel corners are never missed.
    let strong_count = clusters.iter().filter(|c| score_cluster(c) >= 100.0).count();
    if strong_count < 3 {
        let bin_dark = midrange_dark_threshold(gray);
        let dark_clusters = scan_finder_clusters(&bin_dark, w, h);
        for dcl in dark_clusters {
            if score_cluster(&dcl) < 40.0 {
                continue;
            }
            let dup = clusters.iter().any(|c| {
                let thresh = (c.module_size * 3.0).max(12.0);
                (c.cx - dcl.cx).abs() < thresh && (c.cy - dcl.cy).abs() < thresh
            });
            if !dup {
                clusters.push(dcl);
            }
        }
    }

    // Rank genuine 7x7 finders by template contrast * sqrt(votes) so real corners always top the list.
    clusters.sort_by(|a, b| {
        let sa = score_cluster(a) * (a.votes as f64).sqrt();
        let sb = score_cluster(b) * (b.votes as f64).sqrt();
        sb.total_cmp(&sa)
    });

    if clusters.len() < 3 {
        return Err(FocodeError::Vision(format!(
            "found only {} standard corner finders (need 3)",
            clusters.len()
        )));
    }

    // Select the best triplet forming a near-right isosceles triangle (TL, TR, BL).
    let top_n = clusters.len().min(12);
    let mut best_triplet: Option<(usize, usize, usize, f64)> = None;

    for i in 0..top_n {
        for j in (i + 1)..top_n {
            for k in (j + 1)..top_n {
                let pts = [
                    Pt::new(clusters[i].cx, clusters[i].cy),
                    Pt::new(clusters[j].cx, clusters[j].cy),
                    Pt::new(clusters[k].cx, clusters[k].cy),
                ];
                let d01 = pts[0].dist(pts[1]);
                let d12 = pts[1].dist(pts[2]);
                let d20 = pts[2].dist(pts[0]);
                let min_d = d01.min(d12).min(d20);
                let max_d = d01.max(d12).max(d20);
                if min_d < 40.0 {
                    continue;
                }
                // Check module size consistency among the 3 finders.
                let m0 = clusters[i].module_size;
                let m1 = clusters[j].module_size;
                let m2 = clusters[k].module_size;
                let m_min = m0.min(m1).min(m2);
                let m_max = m0.max(m1).max(m2);
                if m_max > m_min * 2.0 {
                    continue;
                }
                // Identify hypotenuse (longest side); opposite vertex is TL.
                let (tl_l, a_l, b_l, leg1, leg2, hyp) = if d12 >= d01 && d12 >= d20 {
                    (0, 1, 2, d01, d20, d12)
                } else if d20 >= d01 && d20 >= d12 {
                    (1, 0, 2, d01, d12, d20)
                } else {
                    (2, 0, 1, d20, d12, d01)
                };

                // Perspective-tolerant right-angle check (supports 1:1 square, 16:9 landscape, 9:16 portrait).
                let ratio = (leg1 / leg2).max(leg2 / leg1);
                if ratio > 2.65 {
                    continue;
                }
                let expected_hyp = (leg1 * leg1 + leg2 * leg2).sqrt();
                let hyp_err = (hyp - expected_hyp).abs() / expected_hyp;
                if hyp_err > 0.30 {
                    continue;
                }
                let votes_score =
                    (clusters[i].votes + clusters[j].votes + clusters[k].votes) as f64;
                let score = votes_score * (1.0 + max_d / (w.max(h) as f64)) / (1.0 + 3.0 * hyp_err);
                let idxs = [i, j, k];
                if best_triplet.is_none() || score > best_triplet.unwrap().3 {
                    best_triplet = Some((idxs[tl_l], idxs[a_l], idxs[b_l], score));
                }
            }
        }
    }

    let (tl_i, a_i, b_i, _) = best_triplet
        .ok_or_else(|| FocodeError::Vision("could not form valid TL/TR/BL finder triplet".into()))?;

    let tl = Pt::new(clusters[tl_i].cx, clusters[tl_i].cy);
    let pa = Pt::new(clusters[a_i].cx, clusters[a_i].cy);
    let pb = Pt::new(clusters[b_i].cx, clusters[b_i].cy);

    // Order TR and BL so that (TR - TL) x (BL - TL) > 0 (screen coordinates: +x right, +y down).
    let cross = (pa.x - tl.x) * (pb.y - tl.y) - (pa.y - tl.y) * (pb.x - tl.x);
    let ((tr, tr_unit), (bl, bl_unit)) = if cross > 0.0 {
        ((pa, clusters[a_i].module_size), (pb, clusters[b_i].module_size))
    } else {
        ((pb, clusters[b_i].module_size), (pa, clusters[a_i].module_size))
    };
    let tl_unit = clusters[tl_i].module_size;
    let est_unit = (tl_unit + tr_unit + bl_unit) / 3.0;

    // Refine TL, TR, BL centers using each corner's own perspective-local module size!
    let tl = refine_standard_finder_center(gray, tl, tl_unit);
    let tr = refine_standard_finder_center(gray, tr, tr_unit);
    let bl = refine_standard_finder_center(gray, bl, bl_unit);

    // Predict BR via parallelogram and search for the distinct 7x7 BR finder pattern.
    let br_pred = Pt::new(tr.x + bl.x - tl.x, tr.y + bl.y - tl.y);
    let br_est_unit = (tr_unit + bl_unit - tl_unit).clamp(est_unit * 0.65, est_unit * 1.45);
    let br = locate_br_finder(gray, tl, tr, bl, br_pred, br_est_unit)?;

    Ok(([tl, tr, bl, br], est_unit))
}

fn refine_standard_finder_center(gray: &GrayImage, init: Pt, unit: f64) -> Pt {
    // Coarse-to-fine template match against 7x7 1:1:3:1:1 finder using plateau centroid
    // so flat maxima on sharp images lock onto the exact geometric center.
    let mut best = init;
    for &(step, rad) in &[(unit * 0.25, 4i32), (unit * 0.10, 4i32)] {
        let cur = best;
        let mut samples: Vec<(f64, f64, f64)> = Vec::with_capacity(((2 * rad + 1) * (2 * rad + 1)) as usize);
        let mut max_s = f64::NEG_INFINITY;
        for dy in -rad..=rad {
            for dx in -rad..=rad {
                let cx = cur.x + dx as f64 * step;
                let cy = cur.y + dy as f64 * step;
                let s = score_finder_template(gray, cx, cy, unit, false);
                if s > max_s {
                    max_s = s;
                }
                samples.push((cx, cy, s));
            }
        }
        let thresh = max_s - max_s.abs() * 0.015 - 0.5;
        let (mut sx, mut sy, mut cnt) = (0.0, 0.0, 0.0);
        for (cx, cy, s) in samples {
            if s >= thresh {
                sx += cx;
                sy += cy;
                cnt += 1.0;
            }
        }
        if cnt > 0.0 {
            best = Pt::new(sx / cnt, sy / cnt);
        }
    }
    best
}

/// Score a 7x7 finder pattern at `(cx, cy)` with module pitch `unit`.
/// `is_br == false`: standard 1:1:3:1:1 (dark outer ring, bright ring, dark 3x3 center).
/// `is_br == true`: distinct BR (dark outer ring, bright 5x5 interior, dark 1x1 center dot).
fn score_finder_template(gray: &GrayImage, cx: f64, cy: f64, unit: f64, is_br: bool) -> f64 {
    let mut black_sum = 0.0f64;
    let mut black_cnt = 0.0f64;
    let mut white_sum = 0.0f64;
    let mut white_cnt = 0.0f64;

    for dy in -3i32..=3 {
        for dx in -3i32..=3 {
            let px = cx + dx as f64 * unit;
            let py = cy + dy as f64 * unit;
            if px < 1.0 || py < 1.0 || px >= (gray.w - 2) as f64 || py >= (gray.h - 2) as f64 {
                return -1e9;
            }
            let val = gray.sample_bilinear(px, py) as f64;
            let on_outer = dx.abs() == 3 || dy.abs() == 3;
            let is_black = if !is_br {
                on_outer || (dx.abs() <= 1 && dy.abs() <= 1)
            } else {
                on_outer || (dx == 0 && dy == 0)
            };
            if is_black {
                black_sum += val;
                black_cnt += 1.0;
            } else {
                white_sum += val;
                white_cnt += 1.0;
            }
        }
    }
    let mean_w = white_sum / white_cnt;
    let mean_b = black_sum / black_cnt;
    // Higher contrast (white - black) with bonus for crisp BR center dot.
    let mut score = mean_w - mean_b;
    if is_br {
        let center_v = gray.sample_bilinear(cx, cy) as f64;
        score += 0.35 * (mean_w - center_v);
    }
    score
}

/// Search around `br_pred` for the distinct Bottom-Right 7x7 finder.
fn locate_br_finder(
    gray: &GrayImage,
    tl: Pt,
    tr: Pt,
    bl: Pt,
    br_pred: Pt,
    est_unit: f64,
) -> Result<Pt> {
    let span = 0.5 * (tl.dist(tr) + tl.dist(bl));
    let search_rad = (span * 0.28).max(est_unit * 10.0);
    let coarse_step = (est_unit * 0.70).max(2.0);

    let mut best = br_pred;
    let mut best_score = f64::NEG_INFINITY;
    let mut best_unit = est_unit;

    // Coarse search across position + scale change from perspective foreshortening.
    for &scale in &[0.72, 0.85, 1.0, 1.15, 1.30] {
        let u = est_unit * scale;
        let steps = (search_rad / coarse_step).ceil() as i32;
        for iy in -steps..=steps {
            let cy = br_pred.y + iy as f64 * coarse_step;
            if cy < 3.0 * u || cy >= gray.h as f64 - 3.0 * u {
                continue;
            }
            for ix in -steps..=steps {
                let cx = br_pred.x + ix as f64 * coarse_step;
                if cx < 3.0 * u || cx >= gray.w as f64 - 3.0 * u {
                    continue;
                }
                let s = score_finder_template(gray, cx, cy, u, true);
                if s > best_score {
                    best_score = s;
                    best = Pt::new(cx, cy);
                    best_unit = u;
                }
            }
        }
    }

    if best_score < 12.0 {
        return Err(FocodeError::Vision(
            "failed to locate distinct bottom-right finder".into(),
        ));
    }

    // Fine subpixel plateau-centroid refinement around best BR location.
    for &(step, rad) in &[(best_unit * 0.25, 4i32), (best_unit * 0.10, 4i32)] {
        let cur = best;
        let mut samples = Vec::new();
        let mut max_s = f64::NEG_INFINITY;
        for dy in -rad..=rad {
            for dx in -rad..=rad {
                let cx = cur.x + dx as f64 * step;
                let cy = cur.y + dy as f64 * step;
                let s = score_finder_template(gray, cx, cy, best_unit, true);
                if s > max_s {
                    max_s = s;
                }
                samples.push((cx, cy, s));
            }
        }
        let thresh = max_s - max_s.abs() * 0.015 - 0.5;
        let (mut sx, mut sy, mut cnt) = (0.0, 0.0, 0.0);
        for (cx, cy, s) in samples {
            if s >= thresh {
                sx += cx;
                sy += cy;
                cnt += 1.0;
            }
        }
        if cnt > 0.0 {
            best = Pt::new(sx / cnt, sy / cnt);
        }
    }

    Ok(best)
}

/// Compute 3x3 projective homography mapping `src[i] -> dst[i]` (4 point correspondences).
fn compute_homography(src: [Pt; 4], dst: [Pt; 4]) -> Result<Matrix3<f64>> {
    let mut a = SMatrix::<f64, 8, 8>::zeros();
    let mut b = nalgebra::SVector::<f64, 8>::zeros();

    for i in 0..4 {
        let (x, y) = (src[i].x, src[i].y);
        let (u, v) = (dst[i].x, dst[i].y);
        let r0 = 2 * i;
        let r1 = 2 * i + 1;

        a[(r0, 0)] = x;
        a[(r0, 1)] = y;
        a[(r0, 2)] = 1.0;
        a[(r0, 6)] = -u * x;
        a[(r0, 7)] = -u * y;
        b[r0] = u;

        a[(r1, 3)] = x;
        a[(r1, 4)] = y;
        a[(r1, 5)] = 1.0;
        a[(r1, 6)] = -v * x;
        a[(r1, 7)] = -v * y;
        b[r1] = v;
    }

    let h = a
        .lu()
        .solve(&b)
        .ok_or_else(|| FocodeError::Vision("singular homography matrix".into()))?;

    Ok(Matrix3::new(
        h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7], 1.0,
    ))
}

#[inline]
fn apply_homography(h: &Matrix3<f64>, p: Pt) -> Pt {
    let v = h * Vector3::new(p.x, p.y, 1.0);
    Pt::new(v[0] / v[2], v[1] / v[2])
}

/// Camera lens radial distortion model in image-sensor space centered at `(w/2, h/2)`.
/// Matches real Brown-Conrady camera lenses: `u = d * (1 - k1 * r_d^2)`.
#[derive(Debug, Clone, Copy)]
struct LensModel {
    cx: f64,
    cy: f64,
    norm_r: f64,
    k1: f64,
}

impl LensModel {
    fn new(w: usize, h: usize, k1: f64) -> Self {
        Self {
            cx: w as f64 * 0.5,
            cy: h as f64 * 0.5,
            // Half of max image dimension so code corners have r_d <= ~0.85,
            // guaranteeing strict monotonicity of r_d*(1 - k1*r_d^2) for |k1| <= 0.45.
            norm_r: (w.max(h) as f64 * 0.5).max(1.0),
            k1,
        }
    }

    /// Map distorted image pixel `d` -> undistorted planar sensor coordinate `u`.
    #[inline]
    fn undistort(&self, p: Pt) -> Pt {
        if self.k1.abs() < 1e-7 {
            return p;
        }
        let dx = p.x - self.cx;
        let dy = p.y - self.cy;
        let r2 = (dx * dx + dy * dy) / (self.norm_r * self.norm_r);
        let s = 1.0 - self.k1 * r2;
        Pt::new(self.cx + dx * s, self.cy + dy * s)
    }

    /// Map undistorted planar sensor coordinate `u` -> distorted image pixel `d`
    /// by solving `r_d * (1 - k1 * (r_d/norm_r)^2) = r_u` safely on the monotonic branch.
    #[inline]
    fn distort(&self, u: Pt) -> Pt {
        if self.k1.abs() < 1e-7 {
            return u;
        }
        let ux = u.x - self.cx;
        let uy = u.y - self.cy;
        let ru = ux.hypot(uy) / self.norm_r;
        if ru < 1e-9 {
            return u;
        }
        let r_max = if self.k1 > 0.0 {
            (1.0 / (3.0 * self.k1)).sqrt() * 0.98
        } else {
            3.0
        };
        let mut rd = ru.min(r_max * 0.9);
        for _ in 0..8 {
            let f = rd * (1.0 - self.k1 * rd * rd) - ru;
            let df = 1.0 - 3.0 * self.k1 * rd * rd;
            if df <= 1e-3 {
                rd *= 0.85;
                continue;
            }
            let next = (rd - f / df).clamp(0.0, r_max);
            if (next - rd).abs() < 1e-7 {
                rd = next;
                break;
            }
            rd = next;
        }
        let ratio = rd / ru;
        Pt::new(self.cx + ux * ratio, self.cy + uy * ratio)
    }
}

/// Map a grid coordinate `(gx, gy)` to distorted image pixel via `(H_undist, LensModel)`.
#[inline]
fn project_grid_to_image(h_undist: &Matrix3<f64>, lens: &LensModel, gx: f64, gy: f64) -> Pt {
    let u = apply_homography(h_undist, Pt::new(gx, gy));
    lens.distort(u)
}

/// Try reading the hardened monochrome RS(24, 8) header below the Top-Left finder.
/// When `hint` is provided (from an already-locked animated stream), tests the locked
/// `(grid_size, lens_k1)` first for sub-millisecond header recovery.
fn read_monochrome_header(
    gray: &GrayImage,
    corners: [Pt; 4],
    est_unit: f64,
    hint: Option<StreamDecodeHint>,
) -> Result<(FrameHeader, Matrix3<f64>, LensModel)> {
    // Build all valid grid sizes: static multiples of 4 (48..=360) + animated (96..=120).
    let mut all_valid_n: Vec<u16> = (48u16..=360).step_by(4).collect();
    for n in 96u16..=120 {
        if !all_valid_n.contains(&n) {
            all_valid_n.push(n);
        }
    }

    // Build k1 search order: hinted k1 (if any), then 0.0, then interleaved +/- 0.015 steps.
    let mut k1_list = Vec::with_capacity(64);
    if let Some(h) = hint {
        k1_list.push(h.lens_k1);
        k1_list.push((h.lens_k1 - 0.02).clamp(-0.45, 0.44));
        k1_list.push((h.lens_k1 + 0.02).clamp(-0.45, 0.44));
    }
    k1_list.push(0.0f64);
    for step in 1..=30 {
        let v = step as f64 * 0.015;
        k1_list.push(-v);
        k1_list.push(v);
    }

    // Helper: estimate local undistorted scale factor at TL corner for a given LensModel.
    let tl = corners[0];
    let dir_x = {
        let dx = corners[1].x - tl.x;
        let dy = corners[1].y - tl.y;
        let d = dx.hypot(dy).max(1.0);
        Pt::new(dx / d, dy / d)
    };
    let dir_y = {
        let dx = corners[2].x - tl.x;
        let dy = corners[2].y - tl.y;
        let d = dx.hypot(dy).max(1.0);
        Pt::new(dx / d, dy / d)
    };

    for &k1 in &k1_list {
        let lens = LensModel::new(gray.w, gray.h, k1);
        let u_corners = [
            lens.undistort(corners[0]),
            lens.undistort(corners[1]),
            lens.undistort(corners[2]),
            lens.undistort(corners[3]),
        ];

        // Estimate undistorted minor grid dimension `n_est` and likely aspect ratio from TL->TR vs TL->BL.
        let u_tl = u_corners[0];
        let u_step_x = lens
            .undistort(Pt::new(tl.x + dir_x.x * est_unit, tl.y + dir_x.y * est_unit))
            .dist(u_tl);
        let u_step_y = lens
            .undistort(Pt::new(tl.x + dir_y.x * est_unit, tl.y + dir_y.y * est_unit))
            .dist(u_tl);
        let u_unit = (0.5 * (u_step_x + u_step_y)).max(1.0);
        let u_span_x = u_corners[0].dist(u_corners[1]);
        let u_span_y = u_corners[0].dist(u_corners[2]);
        let aspect_ratio = u_span_x / u_span_y.max(1.0);

        let aspect_order = if let Some(h) = hint {
            match h.aspect {
                AspectRatio::Square => [AspectRatio::Square, AspectRatio::Landscape, AspectRatio::Portrait],
                AspectRatio::Landscape => [AspectRatio::Landscape, AspectRatio::Square, AspectRatio::Portrait],
                AspectRatio::Portrait => [AspectRatio::Portrait, AspectRatio::Square, AspectRatio::Landscape],
            }
        } else if aspect_ratio > 1.32 {
            [AspectRatio::Landscape, AspectRatio::Square, AspectRatio::Portrait]
        } else if aspect_ratio < 0.76 {
            [AspectRatio::Portrait, AspectRatio::Square, AspectRatio::Landscape]
        } else {
            [AspectRatio::Square, AspectRatio::Landscape, AspectRatio::Portrait]
        };

        let n_est = ((u_span_x.min(u_span_y) / u_unit) + 7.0).round() as i32;

        // Sort valid grid sizes by proximity to undistorted minor-axis `n_est`.
        let mut candidates = all_valid_n.clone();
        candidates.sort_by_key(|&n| (n as i32 - n_est).abs());
        if let Some(h) = hint {
            if let Some(pos) = candidates.iter().position(|&n| n == h.grid_size) {
                candidates.remove(pos);
            }
            candidates.insert(0, h.grid_size);
        }
        let max_try = if hint.is_some() { 4 } else { 28 };
        let aspects_to_try = if hint.is_some() { 1 } else { 2 };

        for &aspect_try in aspect_order.iter().take(aspects_to_try) {
            for &n_try in candidates.iter().take(max_try) {
                let (gw, gh) = aspect_try.dimensions(n_try);
                let gwf = gw as f64;
                let ghf = gh as f64;
                let src = [
                    Pt::new(3.5, 3.5),
                    Pt::new(gwf - 3.5, 3.5),
                    Pt::new(3.5, ghf - 3.5),
                    Pt::new(gwf - 3.5, ghf - 3.5),
                ];
                let Ok(h_u) = compute_homography(src, u_corners) else {
                    continue;
                };

                // Measure local black and white levels directly from the Top-Left finder.
                let mut b_sum = 0.0f32;
                let mut w_sum = 0.0f32;
                for dy in 2..=4 {
                    for dx in 2..=4 {
                        let p = project_grid_to_image(&h_u, &lens, dx as f64 + 0.5, dy as f64 + 0.5);
                        b_sum += gray.sample_bilinear(p.x, p.y);
                    }
                }
                let white_pts = [(1, 1), (2, 1), (3, 1), (4, 1), (5, 1), (1, 5), (5, 5), (7, 3)];
                for &(wx, wy) in &white_pts {
                    let p = project_grid_to_image(&h_u, &lens, wx as f64 + 0.5, wy as f64 + 0.5);
                    w_sum += gray.sample_bilinear(p.x, p.y);
                }
                let l_black = b_sum / 9.0;
                let l_white = w_sum / white_pts.len() as f32;
                let denom = (l_white - l_black).max(10.0);

                let mut cw = [0u8; 24];
                let mut byte_conf = [1.0f32; 24];
                let mut bit_idx = 0usize;

                for dy in 0..HEADER_H {
                    for dx in 0..HEADER_W {
                        let gx = (HEADER_X + dx) as f64;
                        let gy = (HEADER_Y + dy) as f64;
                        let mut acc = 0.0f32;
                        for &(ox, oy) in
                            &[(0.5, 0.5), (0.35, 0.5), (0.65, 0.5), (0.5, 0.35), (0.5, 0.65)]
                        {
                            let p = project_grid_to_image(&h_u, &lens, gx + ox, gy + oy);
                            acc += gray.sample_bilinear(p.x, p.y);
                        }
                        let v = ((acc / 5.0 - l_black) / denom).clamp(0.0, 1.0);
                        let bit = u8::from(v >= 0.5);
                        let conf = (v - 0.5).abs();
                        let b_i = bit_idx / 8;
                        if bit != 0 {
                            cw[b_i] |= 1 << (7 - (bit_idx % 8));
                        }
                        byte_conf[b_i] = byte_conf[b_i].min(conf);
                        bit_idx += 1;
                    }
                }

                let decoded = FrameHeader::decode_rs(&cw, &[]).or_else(|_| {
                    let mut erasures: Vec<(usize, f32)> = byte_conf
                        .iter()
                        .enumerate()
                        .filter(|&(_, &c)| c < 0.14)
                        .map(|(i, &c)| (i, c))
                        .collect();
                    erasures.sort_by(|a, b| a.1.total_cmp(&b.1));
                    erasures.truncate(10);
                    let pos: Vec<usize> = erasures.iter().map(|&(i, _)| i).collect();
                    FrameHeader::decode_rs(&cw, &pos)
                });

                if let Ok(hdr) = decoded {
                    let (egw, egh) = hdr.dimensions();
                    let src_exact = [
                        Pt::new(3.5, 3.5),
                        Pt::new(egw as f64 - 3.5, 3.5),
                        Pt::new(3.5, egh as f64 - 3.5),
                        Pt::new(egw as f64 - 3.5, egh as f64 - 3.5),
                    ];
                    let h_exact = compute_homography(src_exact, u_corners)?;
                    return Ok((hdr, h_exact, lens));
                }
            }
        }
    }

    Err(FocodeError::Vision(
        "failed to decode hardened monochrome frame header".into(),
    ))
}

/// Score a 3x3 alignment marker (8 Black outer cells, 1 White center cell) at grid coordinate `(gx, gy)`.
fn score_alignment_marker(gray: &GrayImage, h: &Matrix3<f64>, p_img: Pt, step_x: Pt, step_y: Pt) -> f64 {
    let center = gray.sample_bilinear(p_img.x, p_img.y) as f64;
    let mut ring_sum = 0.0f64;
    for dy in -1i32..=1 {
        for dx in -1i32..=1 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let qx = p_img.x + dx as f64 * step_x.x + dy as f64 * step_y.x;
            let qy = p_img.y + dx as f64 * step_x.y + dy as f64 * step_y.y;
            ring_sum += gray.sample_bilinear(qx, qy) as f64;
        }
    }
    let _ = h;
    center - (ring_sum / 8.0)
}

/// Combined projective + radial lens model + piecewise bilinear residual warp across `24x24` tiles.
struct MeshWarp {
    h_u: Matrix3<f64>,
    lens: LensModel,
    /// Per-mesh-node residual `(tracked - predicted)` in image pixels.
    residuals: Vec<Vec<Pt>>,
}

/// Track all interior `S = 24` alignment mesh nodes to subpixel accuracy,
/// estimating the exact image-space lens distortion `k1` across all alignment markers first.
fn track_alignment_mesh(
    gray: &GrayImage,
    layout: &FrameLayout,
    corners: [Pt; 4],
) -> Result<MeshWarp> {
    let mx = layout.mesh_coords_x.len();
    let my = layout.mesh_coords_y.len();
    let gwf = layout.grid_w as f64;
    let ghf = layout.grid_h as f64;
    let src_corners = [
        Pt::new(3.5, 3.5),
        Pt::new(gwf - 3.5, 3.5),
        Pt::new(3.5, ghf - 3.5),
        Pt::new(gwf - 3.5, ghf - 3.5),
    ];

    let eval_k1 = |k1: f64| -> Option<(f64, Matrix3<f64>, LensModel)> {
        let lens = LensModel::new(gray.w, gray.h, k1);
        let u_corners = [
            lens.undistort(corners[0]),
            lens.undistort(corners[1]),
            lens.undistort(corners[2]),
            lens.undistort(corners[3]),
        ];
        let h_u = compute_homography(src_corners, u_corners).ok()?;
        let mut total = 0.0f64;
        for &(ax, ay) in &layout.alignment_nodes {
            let gx = ax as f64 + 0.5;
            let gy = ay as f64 + 0.5;
            let base = project_grid_to_image(&h_u, &lens, gx, gy);
            let px1 = project_grid_to_image(&h_u, &lens, gx + 1.0, gy);
            let py1 = project_grid_to_image(&h_u, &lens, gx, gy + 1.0);
            let sx = Pt::new(px1.x - base.x, px1.y - base.y);
            let sy = Pt::new(py1.x - base.x, py1.y - base.y);
            total += score_alignment_marker(gray, &h_u, base, sx, sy);
        }
        Some((total, h_u, lens))
    };

    // Coarse 1D sweep over image-space k1 in [-0.52, +0.44] using plateau-centroid averaging
    // so flat maxima on sharp images lock onto the exact center k1 (e.g. 0.00 instead of -0.04).
    let mut coarse_samples: Vec<(f64, f64)> = Vec::with_capacity(25);
    let mut best_total = f64::NEG_INFINITY;
    for step_i in -13i32..=11 {
        let k1 = step_i as f64 * 0.04;
        if let Some((total, _, _)) = eval_k1(k1) {
            if total > best_total {
                best_total = total;
            }
            coarse_samples.push((k1, total));
        }
    }
    let coarse_thresh = best_total - best_total.abs() * 0.005 - 0.5;
    let (mut k_sum, mut k_cnt) = (0.0, 0.0);
    for &(k1, total) in &coarse_samples {
        if total >= coarse_thresh {
            k_sum += k1;
            k_cnt += 1.0;
        }
    }
    let coarse_k1 = if k_cnt > 0.0 { k_sum / k_cnt } else { 0.0 };

    // Fine 1D sweep around coarse_k1 (آ±0.04 in 0.005 steps) with plateau-centroid averaging.
    let mut fine_samples: Vec<(f64, f64)> = Vec::with_capacity(17);
    let mut fine_best = f64::NEG_INFINITY;
    for step_i in -8i32..=8 {
        let k1 = (coarse_k1 + step_i as f64 * 0.005).clamp(-0.55, 0.45);
        if let Some((total, _, _)) = eval_k1(k1) {
            if total > fine_best {
                fine_best = total;
            }
            fine_samples.push((k1, total));
        }
    }
    let fine_thresh = fine_best - fine_best.abs() * 0.003 - 0.25;
    let (mut fk_sum, mut fk_cnt) = (0.0, 0.0);
    for &(k1, total) in &fine_samples {
        if total >= fine_thresh {
            fk_sum += k1;
            fk_cnt += 1.0;
        }
    }
    let best_k1 = if fk_cnt > 0.0 {
        fk_sum / fk_cnt
    } else {
        coarse_k1
    };

    let (_, h_u, lens) = eval_k1(best_k1)
        .ok_or_else(|| FocodeError::Vision("failed to compute lens-corrected homography".into()))?;

    // Refine every mesh node locally to subpixel precision and record its residual offset.
    let mut residuals = vec![vec![Pt::new(0.0, 0.0); mx]; my];
    for (iy, &ay) in layout.mesh_coords_y.iter().enumerate() {
        for (ix, &ax) in layout.mesh_coords_x.iter().enumerate() {
            if (ix == 0 || ix == mx - 1) && (iy == 0 || iy == my - 1) {
                continue; // 4 corner finders have zero residual by construction.
            }

            let gx = ax as f64 + 0.5;
            let gy = ay as f64 + 0.5;
            let pred = project_grid_to_image(&h_u, &lens, gx, gy);

            if !layout.alignment_nodes.contains(&(ax, ay)) {
                continue;
            }

            let px1 = project_grid_to_image(&h_u, &lens, gx + 1.0, gy);
            let py1 = project_grid_to_image(&h_u, &lens, gx, gy + 1.0);
            let sx = Pt::new(px1.x - pred.x, px1.y - pred.y);
            let sy = Pt::new(py1.x - pred.x, py1.y - pred.y);
            let cell_px_local = sx.x.hypot(sx.y).max(sy.x.hypot(sy.y)).max(2.0);

            // Track the isolated 1x1 white center inside the 3x3 black alignment ring using an
            // intensity-weighted centroid. Unlike template subtraction against outer rings,
            // staying within آ±0.85 cells of the bright center is 100% immune to adjacent bright
            // data cells on dark-mode TriSquare/SpatialDark frames (0.05px subpixel accuracy).
            let rad0 = (cell_px_local * 0.85).ceil() as i32;
            let mut best_x = pred.x.round() as i32;
            let mut best_y = pred.y.round() as i32;
            let mut best_v = -1.0f32;
            for dy in -rad0..=rad0 {
                for dx in -rad0..=rad0 {
                    let cx = (pred.x.round() as i32 + dx).clamp(0, gray.w as i32 - 1);
                    let cy = (pred.y.round() as i32 + dy).clamp(0, gray.h as i32 - 1);
                    let v = gray.data[cy as usize * gray.w + cx as usize] as f32;
                    if v > best_v {
                        best_v = v;
                        best_x = cx;
                        best_y = cy;
                    }
                }
            }
            let rad = (cell_px_local * 0.85).ceil() as i32;
            let mut min_v = 255.0f32;
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    let cx = (best_x + dx).clamp(0, gray.w as i32 - 1);
                    let cy = (best_y + dy).clamp(0, gray.h as i32 - 1);
                    min_v = min_v.min(gray.data[cy as usize * gray.w + cx as usize] as f32);
                }
            }
            let thresh = min_v + 0.5 * (best_v - min_v);
            let (mut sum_x, mut sum_y, mut sum_w) = (0.0f64, 0.0f64, 0.0f64);
            for dy in -rad..=rad {
                for dx in -rad..=rad {
                    let cx = (best_x + dx).clamp(0, gray.w as i32 - 1);
                    let cy = (best_y + dy).clamp(0, gray.h as i32 - 1);
                    let v = gray.data[cy as usize * gray.w + cx as usize] as f32;
                    if v > thresh {
                        let w = (v - thresh) as f64;
                        sum_x += cx as f64 * w;
                        sum_y += cy as f64 * w;
                        sum_w += w;
                    }
                }
            }
            if sum_w > 1e-3 && (best_v - min_v) >= 30.0 {
                let c_pt = Pt::new(sum_x / sum_w, sum_y / sum_w);
                if c_pt.dist(pred) < cell_px_local * 1.25 {
                    residuals[iy][ix] = Pt::new(c_pt.x - pred.x, c_pt.y - pred.y);
                }
            }
        }
    }

    Ok(MeshWarp {
        h_u,
        lens,
        residuals,
    })
}

/// Exact projective + radial lens mapping plus piecewise bilinear residual correction per `24x24` tile.
#[inline]
fn map_grid_piecewise(layout: &FrameLayout, warp: &MeshWarp, gx: f64, gy: f64) -> Pt {
    let base = project_grid_to_image(&warp.h_u, &warp.lens, gx, gy);

    let find_tile = |coords: &[u16], v: f64| -> (usize, f64) {
        let m = coords.len();
        let mut idx = 0usize;
        while idx + 2 < m && v > coords[idx + 1] as f64 + 0.5 {
            idx += 1;
        }
        let c0 = coords[idx] as f64 + 0.5;
        let c1 = coords[idx + 1] as f64 + 0.5;
        let t = ((v - c0) / (c1 - c0)).clamp(0.0, 1.0);
        (idx, t)
    };

    let (ix, tx) = find_tile(&layout.mesh_coords_x, gx);
    let (iy, ty) = find_tile(&layout.mesh_coords_y, gy);

    let r00 = warp.residuals[iy][ix];
    let r10 = warp.residuals[iy][ix + 1];
    let r01 = warp.residuals[iy + 1][ix];
    let r11 = warp.residuals[iy + 1][ix + 1];

    let top_x = r00.x + (r10.x - r00.x) * tx;
    let top_y = r00.y + (r10.y - r00.y) * tx;
    let bot_x = r01.x + (r11.x - r01.x) * tx;
    let bot_y = r01.y + (r11.y - r01.y) * tx;

    Pt::new(
        base.x + top_x + (bot_x - top_x) * ty,
        base.y + top_y + (bot_y - top_y) * ty,
    )
}

/// Sample the central ~40% of a cell `(x, y)` using a 3x3 subgrid at offsets `{0.32, 0.50, 0.68}`.
fn sample_cell_rgb(img: &RgbImage, layout: &FrameLayout, warp: &MeshWarp, x: u16, y: u16) -> [f32; 3] {
    let mut acc = [0.0f32; 3];
    const OFFSETS: [f64; 3] = [0.32, 0.50, 0.68];
    for &oy in &OFFSETS {
        for &ox in &OFFSETS {
            let p = map_grid_piecewise(layout, warp, x as f64 + ox, y as f64 + oy);
            let rgb = sample_rgb_bilinear(img, p.x, p.y);
            acc[0] += rgb[0];
            acc[1] += rgb[1];
            acc[2] += rgb[2];
        }
    }
    [acc[0] / 9.0, acc[1] / 9.0, acc[2] / 9.0]
}

fn sample_cell_luma(gray: &GrayImage, layout: &FrameLayout, warp: &MeshWarp, x: u16, y: u16) -> f32 {
    let mut acc = 0.0f32;
    const OFFSETS: [f64; 3] = [0.32, 0.50, 0.68];
    for &oy in &OFFSETS {
        for &ox in &OFFSETS {
            let p = map_grid_piecewise(layout, warp, x as f64 + ox, y as f64 + oy);
            acc += gray.sample_bilinear(p.x, p.y);
        }
    }
    acc / 9.0
}

/// Convert normalized sRGB `[0..1]^3` into perceptually uniform CIE L*a*b* (D65).
#[inline]
fn rgb_to_lab(rgb: [f32; 3]) -> [f32; 3] {
    let lin = |c: f32| -> f32 {
        let c = c.clamp(0.0, 1.0);
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    let r = lin(rgb[0]);
    let g = lin(rgb[1]);
    let b = lin(rgb[2]);

    // sRGB -> CIE XYZ (D65 reference white: Xn=0.95047, Yn=1.0, Zn=1.08883)
    let x = (0.4124564 * r + 0.3575761 * g + 0.1804375 * b) / 0.95047;
    let y = 0.2126729 * r + 0.7151522 * g + 0.0721750 * b;
    let z = (0.0193339 * r + 0.1191920 * g + 0.9503041 * b) / 1.08883;

    let f = |t: f32| -> f32 {
        if t > 0.008856 {
            t.cbrt()
        } else {
            7.787 * t + 16.0 / 116.0
        }
    };
    let fx = f(x);
    let fy = f(y);
    let fz = f(z);

    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Compute component-wise median of a list of CIELAB triples (robust against specular glare outliers).
fn median_lab(samples: &[[f32; 3]]) -> [f32; 3] {
    if samples.is_empty() {
        return [50.0, 0.0, 0.0];
    }
    let mut out = [0.0f32; 3];
    for c in 0..3 {
        let mut vals: Vec<f32> = samples.iter().map(|s| s[c]).collect();
        vals.sort_by(|a, b| a.total_cmp(b));
        out[c] = vals[vals.len() / 2];
    }
    out
}

/// Classify a CIELAB sample against a dynamic reference palette `refs` using DeltaE*ab.
/// Returns `(best_color_idx, confidence_margin in [0, 1])`.
#[inline]
fn classify_lab(sample: [f32; 3], refs: &[[f32; 3]]) -> (usize, f32) {
    let mut best_idx = 0usize;
    let mut best_d = f32::INFINITY;
    let mut second_d = f32::INFINITY;

    for (i, r) in refs.iter().enumerate() {
        let dl = sample[0] - r[0];
        let da = sample[1] - r[1];
        let db = sample[2] - r[2];
        let d = (dl * dl + da * da + db * db).sqrt();
        if d < best_d {
            second_d = best_d;
            best_d = d;
            best_idx = i;
        } else if d < second_d {
            second_d = d;
        }
    }

    let conf = ((second_d - best_d) / (second_d + best_d + 1e-4)).clamp(0.0, 1.0);
    (best_idx, conf)
}

/// Build per-tile dynamic CIELAB reference palettes by reading:
/// 1. The Bottom Color Palette Reference Strip (`layout.ref_bar_swatches`) as global ground-truth palette
///    under the actual print/screen/lighting conditions (zero hardcoded color assumptions!).
/// 2. Surrounding local `2x(C/2)` calibration patches (`layout.color_patches`) per tile to adapt to
///    asymmetric 40% illumination gradients across the frame.
fn build_tile_lab_palettes(
    img: &RgbImage,
    layout: &FrameLayout,
    warp: &MeshWarp,
) -> Vec<Vec<Vec<[f32; 3]>>> {
    let color_count = layout.palette.color_count();
    let tiles_x = layout.mesh_coords_x.len() - 1;
    let tiles_y = layout.mesh_coords_y.len() - 1;

    // Step 1: Sample the dynamic Bottom Color Reference Bar across the bottom edge.
    let mut bar_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
    for sw in &layout.ref_bar_swatches {
        let mut rgb_acc = [0.0f32; 3];
        let cnt = (sw.width as usize * sw.height as usize) as f32;
        for dy in 0..sw.height {
            for dx in 0..sw.width {
                let c = sample_cell_rgb(img, layout, warp, sw.origin_x + dx, sw.origin_y + dy);
                rgb_acc[0] += c[0];
                rgb_acc[1] += c[1];
                rgb_acc[2] += c[2];
            }
        }
        let avg_rgb = [rgb_acc[0] / cnt, rgb_acc[1] / cnt, rgb_acc[2] / cnt];
        bar_buckets[(sw.color_idx as usize) % color_count].push(rgb_to_lab(avg_rgb));
    }

    let mut global_ref: Vec<[f32; 3]> = (0..color_count)
        .map(|c| median_lab(&bar_buckets[c]))
        .collect();

    // Step 2: Sample distributed local calibration patches and reject glare-corrupted ones.
    let mut patch_samples: Vec<(f64, f64, Vec<[f32; 3]>)> = Vec::new();
    for patch in &layout.color_patches {
        let mut labs = vec![[0.0f32; 3]; color_count];
        let mut min_l = f32::INFINITY;
        let mut max_l = f32::NEG_INFINITY;
        for dy in 0..patch.patch_h {
            for dx in 0..patch.patch_w {
                let c_idx = (dy * patch.patch_w + dx) as usize;
                if c_idx < color_count {
                    let obs = sample_cell_rgb(
                        img,
                        layout,
                        warp,
                        patch.origin_x + dx,
                        patch.origin_y + dy,
                    );
                    let lab = rgb_to_lab(obs);
                    min_l = min_l.min(lab[0]);
                    max_l = max_l.max(lab[0]);
                    labs[c_idx] = lab;
                }
            }
        }
        // Reject glare-washed patches where all colors collapse toward saturated white.
        // Uses pairwise CIELAB DeltaE (rather than luminance range alone) so arbitrary custom
        // chromatic palettes (e.g. Red/Green/Blue without black/white) are accepted cleanly.
        let mut max_pair_de = 0.0f32;
        for i in 0..color_count {
            for j in (i + 1)..color_count {
                let dl = labs[i][0] - labs[j][0];
                let da = labs[i][1] - labs[j][1];
                let db = labs[i][2] - labs[j][2];
                let de = (dl * dl + da * da + db * db).sqrt();
                if de > max_pair_de {
                    max_pair_de = de;
                }
            }
        }
        if min_l < 92.0 && max_pair_de > 22.0 {
            patch_samples.push((patch.node_x as f64, patch.node_y as f64, labs));
        }
    }

    // If reference bar was partially occluded, refine global_ref from all healthy patches.
    if bar_buckets.iter().any(Vec::is_empty) && !patch_samples.is_empty() {
        for c in 0..color_count {
            let vals: Vec<[f32; 3]> = patch_samples.iter().map(|p| p.2[c]).collect();
            global_ref[c] = median_lab(&vals);
        }
    }

    // Step 3: For each 24x24 tile, compute local median CIELAB palette from the 5 nearest healthy patches.
    let mut tile_pals = vec![vec![global_ref.clone(); tiles_x]; tiles_y];
    if !patch_samples.is_empty() {
        for ty in 0..tiles_y {
            let cy = 0.5 * (layout.mesh_coords_y[ty] as f64 + layout.mesh_coords_y[ty + 1] as f64);
            for tx in 0..tiles_x {
                let cx =
                    0.5 * (layout.mesh_coords_x[tx] as f64 + layout.mesh_coords_x[tx + 1] as f64);
                let mut by_dist: Vec<(f64, usize)> = patch_samples
                    .iter()
                    .enumerate()
                    .map(|(i, &(px, py, _))| ((px - cx).hypot(py - cy), i))
                    .collect();
                by_dist.sort_by(|a, b| a.0.total_cmp(&b.0));

                let take = by_dist.len().min(5);
                let mut local_pal = vec![[0.0f32; 3]; color_count];
                for c in 0..color_count {
                    let mut vals = Vec::with_capacity(take);
                    for &(_, idx) in by_dist.iter().take(take) {
                        vals.push(patch_samples[idx].2[c]);
                    }
                    local_pal[c] = median_lab(&vals);
                }
                tile_pals[ty][tx] = local_pal;
            }
        }
    }

    tile_pals
}

/// Build per-tile `(L_black, L_white)` local illumination bounds for mono mode using
/// robust 10th/90th percentiles of sampled data-cell luma per tile (immune to 1x1 alignment-dot
/// blur darkening and 3% specular glare, since scrambling guarantees 50/50 bit balance).
fn build_tile_mono_bounds(
    gray: &GrayImage,
    layout: &FrameLayout,
    warp: &MeshWarp,
) -> Vec<Vec<(f32, f32)>> {
    let tiles_x = layout.mesh_coords_x.len() - 1;
    let tiles_y = layout.mesh_coords_y.len() - 1;
    let mut tile_lumas: Vec<Vec<Vec<f32>>> = vec![vec![Vec::new(); tiles_x]; tiles_y];

    let tile_index = |coords: &[u16], tiles: usize, v: u16| -> usize {
        let mut idx = 0usize;
        while idx + 1 < tiles && v > coords[idx + 1] {
            idx += 1;
        }
        idx
    };

    for &(x, y) in &layout.data_cells {
        let tx = tile_index(&layout.mesh_coords_x, tiles_x, x);
        let ty = tile_index(&layout.mesh_coords_y, tiles_y, y);
        let luma = sample_cell_luma(gray, layout, warp, x, y);
        tile_lumas[ty][tx].push(luma);
    }

    let mut tile_bounds = vec![vec![(20.0f32, 235.0f32); tiles_x]; tiles_y];
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let vals = &mut tile_lumas[ty][tx];
            if vals.len() >= 20 {
                vals.sort_by(|a, b| a.total_cmp(b));
                let n = vals.len();
                let b_val = vals[(n as f32 * 0.12) as usize];
                let w_val = vals[((n as f32 * 0.88) as usize).min(n - 1)];
                if w_val - b_val > 15.0 {
                    tile_bounds[ty][tx] = (b_val, w_val);
                }
            }
        }
    }
    tile_bounds
}

/// Full raw frame decode returning `(FrameHeader, rs_decoded_bytes, FrameDecodeMetrics)`.
fn decode_raw_frame(img: &RgbImage) -> Result<(FrameHeader, Vec<u8>, FrameDecodeMetrics)> {
    let (h, b, m, _) = decode_raw_frame_with_hint(img, None)?;
    Ok((h, b, m))
}

fn decode_raw_frame_with_hint(
    img: &RgbImage,
    hint: Option<StreamDecodeHint>,
) -> Result<(FrameHeader, Vec<u8>, FrameDecodeMetrics, f64)> {
    let gray = GrayImage::from_rgb(img);

    // 1. Find 4 asymmetric corner finders + orientation.
    let (corners, est_unit) = detect_four_corners(&gray)?;

    // 2. Read hardened monochrome header + compute exact homography.
    let (header, _homography, _lens) = read_monochrome_header(&gray, corners, est_unit, hint)?;

    let palette = header.palette();
    let layout = FrameLayout::build_with_options(header.grid_size, palette, header.aspect());

    // 3. Track internal S=24 alignment mesh with image-space radial distortion estimation.
    let mesh = track_alignment_mesh(&gray, &layout, corners)?;
    let used_k1 = mesh.lens.k1;

    // Fast path for TriSquare 5-shape + Dark Anti-Bloom frames (magic_version in 0x08/0x09/0x0D/0x0F):
    if header.is_trisquare() {
        let (data, rs_corr, erasures, rs_total) =
            crate::trisquare::decode_trisquare_cells(&layout, &header, |gx, gy| {
                let p = map_grid_piecewise(&layout, &mesh, gx, gy);
                sample_rgb_bilinear(img, p.x, p.y)
            })?;
        let estimated_ber = if rs_total > 0 {
            (rs_corr as f64 * 1.5) / (rs_total as f64 * 8.0)
        } else {
            0.0
        };
        let metrics = FrameDecodeMetrics {
            mode: header.mode(),
            grid_size: header.grid_size,
            ecc_level: header.ecc_level,
            rs_symbols_corrected: rs_corr,
            erasures_used: erasures,
            raw_bytes_checked: rs_total,
            estimated_ber,
        };
        return Ok((header, data, metrics, used_k1));
    }

    // 4. Local calibration & central cell sampling.
    let frame_id: u32 = if header.is_animated {
        header.droplet_id() as u32
    } else {
        0
    };
    let num_cells = layout.data_cells.len();
    let cap_bytes = layout.raw_byte_capacity();
    let total_bits = cap_bytes * 8;

    let mut raw_bytes = vec![0u8; cap_bytes];
    let mut byte_conf = vec![1.0f32; cap_bytes];

    let tiles_x = layout.mesh_coords_x.len() - 1;
    let tiles_y = layout.mesh_coords_y.len() - 1;
    let tile_index_x = |v: u16| -> usize {
        let mut idx = 0usize;
        while idx + 1 < tiles_x && v > layout.mesh_coords_x[idx + 1] {
            idx += 1;
        }
        idx
    };
    let tile_index_y = |v: u16| -> usize {
        let mut idx = 0usize;
        while idx + 1 < tiles_y && v > layout.mesh_coords_y[idx + 1] {
            idx += 1;
        }
        idx
    };

    let gw = layout.grid_w as usize;
    let gh = layout.grid_h as usize;

    if palette.is_color() {
        let tile_pals = build_tile_lab_palettes(img, &layout, &mesh);
        let mut sym_grid = vec![0u8; gw * gh];
        let mut conf_grid = vec![1.0f32; gw * gh];
        let mut is_bright_white = vec![false; gw * gh];

        for &(x, y) in &layout.data_cells {
            let obs = sample_cell_rgb(img, &layout, &mesh, x, y);
            let lab = rgb_to_lab(obs);
            let tx = tile_index_x(x);
            let ty = tile_index_y(y);
            let (c_idx, conf) = classify_lab(lab, &tile_pals[ty][tx]);
            let idx = y as usize * gw + x as usize;
            sym_grid[idx] = c_idx as u8;
            conf_grid[idx] = conf;
            is_bright_white[idx] = obs[0] > 0.96 && obs[1] > 0.96 && obs[2] > 0.96;
        }

        // Specular glare erasure pass: saturated white clusters (>= 6/8 neighbors) -> conf = 0.0.
        for &(x, y) in &layout.data_cells {
            let idx = y as usize * gw + x as usize;
            if is_bright_white[idx] {
                let mut white_nbrs = 0usize;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = x as i32 + dx;
                        let ny = y as i32 + dy;
                        if nx >= 0 && ny >= 0 && nx < gw as i32 && ny < gh as i32 {
                            if is_bright_white[ny as usize * gw + nx as usize] {
                                white_nbrs += 1;
                            }
                        }
                    }
                }
                if white_nbrs >= 6 {
                    conf_grid[idx] = 0.0;
                }
            }
        }

        match palette {
            PaletteMode::Colors3 => {
                let num_groups = num_cells / 2;
                let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
                for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                    let (x0, y0) = layout.data_cells[phys_g * 2];
                    let (x1, y1) = layout.data_cells[phys_g * 2 + 1];
                    let idx0 = y0 as usize * gw + x0 as usize;
                    let idx1 = y1 as usize * gw + x1 as usize;
                    let d0 = (sym_grid[idx0] as usize).min(2);
                    let d1 = (sym_grid[idx1] as usize).min(2);
                    let mut val = d0 * 3 + d1;
                    let mut min_c = conf_grid[idx0].min(conf_grid[idx1]);
                    if val >= 8 {
                        min_c = 0.0;
                        val = 0;
                    }
                    let bit_base = logical_g * 3;
                    for k in 0..3 {
                        let bp = bit_base + k;
                        if bp < total_bits {
                            let b_i = bp / 8;
                            if ((val >> (2 - k)) & 1) != 0 {
                                raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                            }
                            byte_conf[b_i] = byte_conf[b_i].min(min_c);
                        }
                    }
                }
            }
            PaletteMode::Colors4 => {
                let num_byte_slots = num_cells / 4;
                let byte_perm = spatial_permutation(num_byte_slots, layout.grid_size, frame_id);
                for (logical_b, &phys_b) in byte_perm.iter().enumerate() {
                    if logical_b >= cap_bytes {
                        break;
                    }
                    let mut b_val = 0u8;
                    let mut min_c = 1.0f32;
                    for sym_k in 0..4usize {
                        let (x, y) = layout.data_cells[phys_b * 4 + sym_k];
                        let idx = y as usize * gw + x as usize;
                        b_val |= (sym_grid[idx] & 0x03) << (6 - sym_k * 2);
                        min_c = min_c.min(conf_grid[idx]);
                    }
                    raw_bytes[logical_b] = b_val;
                    byte_conf[logical_b] = min_c;
                }
            }
            PaletteMode::Colors5 => {
                let num_groups = num_cells / 4;
                let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
                for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                    let mut val = 0usize;
                    let mut min_c = 1.0f32;
                    for sym_k in 0..4usize {
                        let (x, y) = layout.data_cells[phys_g * 4 + sym_k];
                        let idx = y as usize * gw + x as usize;
                        val = val * 5 + (sym_grid[idx] as usize).min(4);
                        min_c = min_c.min(conf_grid[idx]);
                    }
                    if val >= 512 {
                        min_c = 0.0;
                        val &= 0x1FF;
                    }
                    let bit_base = logical_g * 9;
                    for k in 0..9 {
                        let bp = bit_base + k;
                        if bp < total_bits {
                            let b_i = bp / 8;
                            if ((val >> (8 - k)) & 1) != 0 {
                                raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                            }
                            byte_conf[b_i] = byte_conf[b_i].min(min_c);
                        }
                    }
                }
            }
            PaletteMode::Colors6 => {
                let num_groups = num_cells / 4;
                let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
                for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                    let mut val = 0usize;
                    let mut min_c = 1.0f32;
                    for sym_k in 0..4usize {
                        let (x, y) = layout.data_cells[phys_g * 4 + sym_k];
                        let idx = y as usize * gw + x as usize;
                        val = val * 6 + (sym_grid[idx] as usize).min(5);
                        min_c = min_c.min(conf_grid[idx]);
                    }
                    if val >= 1024 {
                        min_c = 0.0;
                        val &= 0x3FF;
                    }
                    let bit_base = logical_g * 10;
                    for k in 0..10 {
                        let bp = bit_base + k;
                        if bp < total_bits {
                            let b_i = bp / 8;
                            if ((val >> (9 - k)) & 1) != 0 {
                                raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                            }
                            byte_conf[b_i] = byte_conf[b_i].min(min_c);
                        }
                    }
                }
            }
            PaletteMode::Colors8 => {
                let perm = spatial_permutation(num_cells, layout.grid_size, frame_id);
                for (logical_i, &phys_idx) in perm.iter().enumerate() {
                    let (x, y) = layout.data_cells[phys_idx];
                    let idx = y as usize * gw + x as usize;
                    let c_idx = sym_grid[idx];
                    let conf = conf_grid[idx];
                    let bit_base = logical_i * 3;
                    for k in 0..3 {
                        let bp = bit_base + k;
                        if bp < total_bits {
                            let b_i = bp / 8;
                            if ((c_idx >> (2 - k)) & 1) != 0 {
                                raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                            }
                            byte_conf[b_i] = byte_conf[b_i].min(conf);
                        }
                    }
                }
            }
            PaletteMode::Colors2 => unreachable!(),
        }
    } else {
        let tile_bounds = build_tile_mono_bounds(&gray, &layout, &mesh);
        let mut norm_grid = vec![0.5f32; gw * gh];
        let mut is_glare_cand = vec![false; gw * gh];
        for &(x, y) in &layout.data_cells {
            let luma = sample_cell_luma(&gray, &layout, &mesh, x, y);
            let tx = tile_index_x(x);
            let ty = tile_index_y(y);
            let (l_black, l_white) = tile_bounds[ty][tx];
            let v = (luma - l_black) / (l_white - l_black).max(15.0);
            let idx = y as usize * gw + x as usize;
            norm_grid[idx] = v;
            is_glare_cand[idx] = v > 1.04 || luma > 246.0;
        }

        let num_byte_slots = num_cells / 8;
        let byte_perm = spatial_permutation(num_byte_slots, layout.grid_size, frame_id);
        for (logical_b, &phys_b) in byte_perm.iter().enumerate() {
            if logical_b >= cap_bytes {
                break;
            }
            for bit_k in 0..8usize {
                let (x, y) = layout.data_cells[phys_b * 8 + bit_k];
                let idx = y as usize * gw + x as usize;
                let v = norm_grid[idx];
                let bit = u8::from(v >= 0.5);
                let mut conf = (v - 0.5).abs();

                if is_glare_cand[idx] {
                    let mut glare_nbrs = 0usize;
                    for dy in -1i32..=1 {
                        for dx in -1i32..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = x as i32 + dx;
                            let ny = y as i32 + dy;
                            if nx >= 0 && ny >= 0 && nx < gw as i32 && ny < gh as i32 {
                                let nidx = ny as usize * gw + nx as usize;
                                if is_glare_cand[nidx] || norm_grid[nidx] > 0.92 {
                                    glare_nbrs += 1;
                                }
                            }
                        }
                    }
                    if glare_nbrs >= 6 {
                        conf = 0.0;
                    }
                }

                if bit != 0 {
                    raw_bytes[logical_b] |= 1 << (7 - bit_k);
                }
                byte_conf[logical_b] = byte_conf[logical_b].min(conf);
            }
        }
    }

    // 5. Descramble + De-interleave + Reed-Solomon Errors-and-Erasures Decode.
    scramble_bytes(&mut raw_bytes, frame_id);

    let expected_data_len = if header.is_animated {
        let aligned_sym = (layout.animated_symbol_capacity(header.ecc_level) / 8) * 8;
        aligned_sym + 2 // symbol_bytes + frame_crc16
    } else {
        header.static_payload_len()
    };

    let rs_total = rs_encoded_len(expected_data_len, header.ecc_level);
    let rs_stats = decode_interleaved(
        &raw_bytes,
        &byte_conf,
        ERASURE_CONF_THRESHOLD,
        expected_data_len,
        header.ecc_level,
    )?;

    let estimated_ber = if rs_total > 0 {
        // Approximate bit error rate from corrected RS byte symbols (~1.5 flipped bits per bad symbol).
        (rs_stats.total_corrected as f64 * 1.5) / (rs_total as f64 * 8.0)
    } else {
        0.0
    };

    let metrics = FrameDecodeMetrics {
        mode: header.mode(),
        grid_size: header.grid_size,
        ecc_level: header.ecc_level,
        rs_symbols_corrected: rs_stats.total_corrected,
        erasures_used: rs_stats.erasures_used,
        raw_bytes_checked: rs_total,
        estimated_ber,
    };

    Ok((header, rs_stats.data, metrics, used_k1))
}

#[derive(Debug, Clone, Serialize)]
pub struct FrameDiagnostic {
    pub stage: String,
    pub error: Option<String>,
    pub unit_px: f64,
    pub grid_w: u16,
    pub grid_h: u16,
    pub colors: usize,
    pub modulation: String,
    pub ecc: String,
    pub lens_k1: f64,
    pub trisquare: Option<crate::trisquare::TriSquareDiagnostic>,
}

/// Non-short-circuiting diagnostic pipeline for live Debug Mode in the Receiver UI.
pub fn diagnose_frame(img: &RgbImage, hint: Option<StreamDecodeHint>) -> FrameDiagnostic {
    let gray = GrayImage::from_rgb(img);
    let (corners, est_unit) = match detect_four_corners(&gray) {
        Ok(v) => v,
        Err(e) => {
            return FrameDiagnostic {
                stage: "CORNERS".into(),
                error: Some(e.to_string()),
                unit_px: 0.0,
                grid_w: 0,
                grid_h: 0,
                colors: 0,
                modulation: String::new(),
                ecc: String::new(),
                lens_k1: 0.0,
                trisquare: None,
            };
        }
    };

    let (header, _h, _lens) = match read_monochrome_header(&gray, corners, est_unit, hint) {
        Ok(v) => v,
        Err(e) => {
            return FrameDiagnostic {
                stage: "HEADER".into(),
                error: Some(e.to_string()),
                unit_px: est_unit,
                grid_w: 0,
                grid_h: 0,
                colors: 0,
                modulation: String::new(),
                ecc: String::new(),
                lens_k1: 0.0,
                trisquare: None,
            };
        }
    };

    let palette = header.palette();
    let layout = FrameLayout::build_with_options(header.grid_size, palette, header.aspect());
    let modulation = if header.is_trisquare() {
        "TriSquare".to_owned()
    } else {
        "Spatial".to_owned()
    };
    let ecc = format!("{:?}", header.ecc_level);

    let mesh = match track_alignment_mesh(&gray, &layout, corners) {
        Ok(m) => m,
        Err(e) => {
            return FrameDiagnostic {
                stage: "MESH".into(),
                error: Some(e.to_string()),
                unit_px: est_unit,
                grid_w: layout.grid_w,
                grid_h: layout.grid_h,
                colors: palette.color_count(),
                modulation,
                ecc,
                lens_k1: 0.0,
                trisquare: None,
            };
        }
    };

    if header.is_trisquare() {
        let diag = crate::trisquare::diagnose_trisquare_cells(&layout, &header, |gx, gy| {
            let p = map_grid_piecewise(&layout, &mesh, gx, gy);
            sample_rgb_bilinear(img, p.x, p.y)
        });
        let stage = if diag.rs_blocks_ok == diag.rs_blocks_total && diag.rs_blocks_total > 0 {
            "OK".to_owned()
        } else {
            format!("RS {}/{}", diag.rs_blocks_ok, diag.rs_blocks_total)
        };
        return FrameDiagnostic {
            stage,
            error: None,
            unit_px: est_unit,
            grid_w: layout.grid_w,
            grid_h: layout.grid_h,
            colors: palette.color_count(),
            modulation,
            ecc,
            lens_k1: mesh.lens.k1,
            trisquare: Some(diag),
        };
    }

    // For Spatial mode, run full decode and report pass/fail.
    match decode_raw_frame_with_hint(img, hint) {
        Ok(_) => FrameDiagnostic {
            stage: "OK".into(),
            error: None,
            unit_px: est_unit,
            grid_w: layout.grid_w,
            grid_h: layout.grid_h,
            colors: palette.color_count(),
            modulation,
            ecc,
            lens_k1: mesh.lens.k1,
            trisquare: None,
        },
        Err(e) => FrameDiagnostic {
            stage: "DECODE".into(),
            error: Some(e.to_string()),
            unit_px: est_unit,
            grid_w: layout.grid_w,
            grid_h: layout.grid_h,
            colors: palette.color_count(),
            modulation,
            ecc,
            lens_k1: mesh.lens.k1,
            trisquare: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{EncodeConfig, PayloadKind, PhysicalProfile};
    use crate::pipeline::encode_static;
    use crate::stress_test::{apply_optical_degradation, OpticalDegradationConfig};

    #[test]
    fn clean_static_roundtrip_all_four_palettes() {
        let payload = b"{\"hello\":\"focode\",\"id\":\"550e8400-e29b-41d4-a716-446655440000\"}";
        for &palette in &[
            PaletteMode::Colors2,
            PaletteMode::Colors4,
            PaletteMode::Colors5,
            PaletteMode::Colors6,
            PaletteMode::Colors8,
        ] {
            let cfg = EncodeConfig {
                color: palette.is_color(),
                palette: Some(palette),
                animation: false,
                profile: PhysicalProfile::Phone,
                payload_kind: PayloadKind::StructuredJson,
                cell_px: 6,
                ..Default::default()
            };
            let enc = encode_static(payload, &cfg).unwrap();
            let dec = decode_single_frame(&enc.image, None).unwrap();
            assert_eq!(dec.header.palette(), palette);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(payload).unwrap(),
                serde_json::from_slice::<serde_json::Value>(&dec.payload).unwrap()
            );
        }
    }

    #[test]
    fn clean_static_roundtrip_all_three_aspect_ratios() {
        let payload = b"{\"aspect\":\"test\",\"data\":\"0123456789abcdef0123456789abcdef\"}".repeat(12);
        for &aspect in &[AspectRatio::Square, AspectRatio::Landscape, AspectRatio::Portrait] {
            let cfg = EncodeConfig {
                color: true,
                palette: Some(PaletteMode::Colors4),
                aspect,
                animation: false,
                profile: PhysicalProfile::Phone,
                payload_kind: PayloadKind::RawBytes,
                cell_px: 6,
                ..Default::default()
            };
            let enc = encode_static(&payload, &cfg).unwrap();
            let dec = decode_single_frame(&enc.image, None).unwrap();
            assert_eq!(dec.header.aspect(), aspect);
            assert_eq!(dec.payload, payload);
        }
    }

    #[test]
    fn debug_180_cell_px_5() {
        let payload = crate::stress_test::generate_realistic_xray_config_25kb(0x2026_0525);
        let cfg = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors8),
            aspect: AspectRatio::Square,
            modulation: crate::config::ModulationKind::Spatial,
            animation: false,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::StructuredJson,
            cell_px: 5,
            ..Default::default()
        };
        let enc = encode_static(&payload, &cfg).unwrap();
        let gray = GrayImage::from_rgb(&enc.image);
        let (corners, unit) = detect_four_corners(&gray).unwrap();
        let (hdr, _, lens) = read_monochrome_header(&gray, corners, unit, None).unwrap();
        eprintln!("N={} w={} unit={unit:.2} hdr_k1={:.3} corners={corners:?}", enc.grid_size, enc.image.width(), lens.k1);
        let layout = FrameLayout::build_with_options(hdr.grid_size, hdr.palette(), hdr.aspect());
        let mesh = track_alignment_mesh(&gray, &layout, corners).unwrap();
        eprintln!("mesh k1={:.4}", mesh.lens.k1);
        let dec = decode_single_frame(&enc.image, None).expect("decode 180x180 cell_px=5");
        assert_eq!(dec.header.grid_size, enc.grid_size);
    }

    #[test]
    fn degraded_static_diagnostic() {
        let payload = b"{\"hello\":\"focode\",\"data\":\"abcdefghijklmnopqrstuvwxyz0123456789\"}".repeat(40);
        let cfg = EncodeConfig {
            color: true,
            animation: false,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            cell_px: 6,
            ..Default::default()
        };
        let enc = encode_static(&payload, &cfg).unwrap();
        let deg = OpticalDegradationConfig::default();
        let img = apply_optical_degradation(&enc.image, &deg, 42);
        let gray = GrayImage::from_rgb(&img);
        let (corners, unit) = detect_four_corners(&gray).expect("corners");
        let span = 0.5 * (corners[0].dist(corners[1]) + corners[0].dist(corners[2]));
        let _n_est = (span / unit) + 7.0;
        let (hdr, _, _) = read_monochrome_header(&gray, corners, unit, None).expect("hdr");
        assert_eq!(hdr.grid_size, enc.grid_size);
        let dec = decode_single_frame(&img, None).expect("decode degraded");
        assert_eq!(dec.payload, payload);
    }

    #[test]
    fn colors3_and_custom_palette_roundtrip() {
        let payload = b"FoCode 3-color ternary + custom user-selected palette test! ".repeat(24);

        // 1. Default 3-color Square static
        let cfg_3c = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors3),
            aspect: AspectRatio::Square,
            animation: false,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            cell_px: 5,
            ..Default::default()
        };
        let enc = encode_static(&payload, &cfg_3c).unwrap();
        let dec = decode_single_frame(&enc.image, None).expect("default 3c static");
        assert_eq!(dec.header.palette(), PaletteMode::Colors3);
        assert_eq!(dec.header.aspect(), AspectRatio::Square);
        assert_eq!(dec.payload, payload);

        // 2. Custom chromatic 3-color (no pure black/white: Purple, Cyan, Amber) in Landscape 16:9 + optical degradation
        let custom_3 = vec![[128, 0, 180], [0, 185, 210], [245, 165, 0]];
        let cfg_custom = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors3),
            custom_palette: Some(custom_3),
            aspect: AspectRatio::Landscape,
            animation: false,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            cell_px: 6,
            ..Default::default()
        };
        let enc_c = encode_static(&payload, &cfg_custom).unwrap();
        let deg = OpticalDegradationConfig {
            tilt_x_deg: 10.0,
            tilt_y_deg: -8.0,
            barrel_k1: -0.05,
            blur_sigma: 0.9,
            scale_factor: 0.96,
            color_temp_kelvin: 4200.0,
            illumination_drop: 0.30,
            glare_area_fraction: 0.0,
            jpeg_quality: 82,
        };
        let degraded = apply_optical_degradation(&enc_c.image, &deg, 77);
        let dec_c = decode_single_frame(&degraded, None).expect("custom chromatic 3c landscape degraded");
        assert_eq!(dec_c.header.palette(), PaletteMode::Colors3);
        assert_eq!(dec_c.header.aspect(), AspectRatio::Landscape);
        assert_eq!(dec_c.payload, payload);

        // 3. Animated 3-color stream with custom palette (Navy, Lime, White)
        let big_payload: Vec<u8> = (0..3200).map(|i| ((i * 37 + 7) % 256) as u8).collect();
        let cfg_anim = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors3),
            custom_palette: Some(vec![[10, 25, 110], [0, 200, 60], [255, 255, 255]]),
            aspect: AspectRatio::Square,
            animation: true,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            animated_grid_size: 96,
            cell_px: 5,
            ..Default::default()
        };
        let stream_enc = crate::pipeline::encode_stream(&big_payload, &cfg_anim).unwrap();
        let mut session = StreamDecoderSession::new(None);
        for id in 0u16..20 {
            let frame = stream_enc.render_droplet(id).unwrap();
            let prog = session.push_frame(&frame);
            if prog.completed {
                break;
            }
        }
        let recovered = session.try_finish().expect("custom 3c animated stream");
        assert_eq!(recovered, big_payload);
    }

    #[test]
    fn dark_anti_bloom_spatial_roundtrip() {
        use crate::config::ModulationKind;

        let payload = b"FoCode Dark Anti-Bloom Spatial Grid: pure black BG + 1px dark gap between cells! ".repeat(25);
        for &pal in &[PaletteMode::Colors4, PaletteMode::Colors8] {
            let cfg = EncodeConfig {
                color: true,
                palette: Some(pal),
                modulation: ModulationKind::SpatialDark,
                aspect: AspectRatio::Square,
                animation: false,
                profile: PhysicalProfile::Phone,
                payload_kind: PayloadKind::RawBytes,
                cell_px: 7,
                ..Default::default()
            };
            let enc = encode_static(&payload, &cfg).unwrap();
            let dec = decode_single_frame(&enc.image, None).expect("clean Dark Anti-Bloom static");
            assert_eq!(dec.header.palette(), pal);
            assert_eq!(dec.payload, payload);

            // Degraded + lifted black screen haze (+35)
            let deg = OpticalDegradationConfig {
                tilt_x_deg: 11.0,
                tilt_y_deg: -8.0,
                barrel_k1: -0.06,
                blur_sigma: 0.9,
                scale_factor: 0.96,
                color_temp_kelvin: 4000.0,
                illumination_drop: 0.30,
                glare_area_fraction: 0.0,
                jpeg_quality: 80,
            };
            let mut hazy = apply_optical_degradation(&enc.image, &deg, 1234);
            for p in hazy.pixels_mut() {
                p[0] = ((p[0] as f32) * 0.85 + 35.0).min(255.0) as u8;
                p[1] = ((p[1] as f32) * 0.85 + 35.0).min(255.0) as u8;
                p[2] = ((p[2] as f32) * 0.85 + 35.0).min(255.0) as u8;
            }
            let dec_hazy = decode_single_frame(&hazy, None).expect("hazy Dark Anti-Bloom static");
            assert_eq!(dec_hazy.payload, payload);
        }
    }

    #[test]
    fn trisquare_all_palettes_degraded_and_stream_roundtrip() {
        use crate::config::ModulationKind;

        let payload = b"FoCode TriSquare: 5 shapes (Square + 4 rotated diagonal halves) x 2/3/4/6/8 colors + Dark Anti-Bloom! ".repeat(20);

        // 1. Clean static roundtrip for ALL 6 palettes (2, 3, 4, 5, 6, 8 colors)
        for &pal in &[
            PaletteMode::Colors2,
            PaletteMode::Colors3,
            PaletteMode::Colors4,
            PaletteMode::Colors5,
            PaletteMode::Colors6,
            PaletteMode::Colors8,
        ] {
            let cfg = EncodeConfig {
                color: pal.is_color(),
                palette: Some(pal),
                modulation: ModulationKind::TriSquare,
                aspect: AspectRatio::Square,
                animation: false,
                profile: PhysicalProfile::Phone,
                payload_kind: PayloadKind::RawBytes,
                cell_px: 8,
                ..Default::default()
            };
            let enc = encode_static(&payload, &cfg).unwrap();
            let dec = decode_single_frame(&enc.image, None)
                .unwrap_or_else(|e| panic!("clean TriSquare {pal} failed: {e}"));
            assert!(dec.header.is_trisquare());
            assert_eq!(dec.header.palette(), pal);
            assert_eq!(dec.payload, payload);
        }

        // 2. Degraded optical + lifted screen haze (+35) on 4-color Landscape 16:9
        let cfg_4c = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors4),
            modulation: ModulationKind::TriSquare,
            aspect: AspectRatio::Landscape,
            animation: false,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            cell_px: 9,
            ..Default::default()
        };
        let enc_4c = encode_static(&payload, &cfg_4c).unwrap();
        let deg = OpticalDegradationConfig {
            tilt_x_deg: 11.0,
            tilt_y_deg: -8.0,
            barrel_k1: -0.06,
            blur_sigma: 0.9,
            scale_factor: 0.96,
            color_temp_kelvin: 4000.0,
            illumination_drop: 0.30,
            glare_area_fraction: 0.0,
            jpeg_quality: 80,
        };
        let mut hazy = apply_optical_degradation(&enc_4c.image, &deg, 2026);
        for p in hazy.pixels_mut() {
            p[0] = ((p[0] as f32) * 0.85 + 35.0).min(255.0) as u8;
            p[1] = ((p[1] as f32) * 0.85 + 35.0).min(255.0) as u8;
            p[2] = ((p[2] as f32) * 0.85 + 35.0).min(255.0) as u8;
        }
        let dec_hazy = decode_single_frame(&hazy, None).expect("hazy TriSquare 4c Landscape");
        assert!(dec_hazy.header.is_trisquare());
        assert_eq!(dec_hazy.header.aspect(), AspectRatio::Landscape);
        assert_eq!(dec_hazy.payload, payload);

        // 3. Animated TriSquare RaptorQ stream with drops (4-color = 4.0 bits/cell!)
        let big_payload: Vec<u8> = (0..6400).map(|i| ((i * 73 + 17) % 256) as u8).collect();
        let cfg_anim = EncodeConfig {
            color: true,
            palette: Some(PaletteMode::Colors4),
            modulation: ModulationKind::TriSquare,
            aspect: AspectRatio::Square,
            animation: true,
            profile: PhysicalProfile::Phone,
            payload_kind: PayloadKind::RawBytes,
            animated_grid_size: 80,
            cell_px: 8,
            ..Default::default()
        };
        let stream_enc = crate::pipeline::encode_stream(&big_payload, &cfg_anim).unwrap();
        let mut session = StreamDecoderSession::new(None);
        for id in 2u16..24 {
            if id % 4 == 0 {
                continue;
            }
            let frame = stream_enc.render_droplet(id).unwrap();
            let prog = session.push_frame(&frame);
            if prog.completed {
                break;
            }
        }
        let recovered = session.try_finish().expect("TriSquare animated stream");
        assert_eq!(recovered, big_payload);
    }
}
