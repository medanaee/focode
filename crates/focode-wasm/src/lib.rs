use focode_core::config::{
    AspectRatio, EccLevel, EncodeConfig, MediaEnvelope, MediaType, ModulationKind, PaletteMode,
    PayloadKind, PhysicalProfile,
};
use focode_core::layout::FrameHeader;
use focode_core::pipeline::{encode_static, encode_stream, estimate_capacity, AnimatedStreamEncoder};
use focode_core::render::rgb_to_rgba_bytes;
use focode_core::stress_test::generate_realistic_xray_config_25kb;
use focode_core::vision::{
    decode_animated_droplet, decode_single_frame, diagnose_frame, DecodedDroplet,
    FrameDecodeMetrics, StreamDecodeHint, StreamDecoderSession,
};
use image::{Rgb, RgbImage};
use js_sys::Uint8Array;
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

#[derive(Debug, Deserialize)]
#[serde(default)]
struct WasmEncodeOptions {
    color: bool,
    /// Optional explicit palette size: 2, 3, 4, 6, or 8 colors.
    colors: Option<u8>,
    /// Optional user-selected RGB color triples `[[r,g,b], ...]` overriding the default palette.
    custom_palette: Option<Vec<[u8; 3]>>,
    /// Frame aspect ratio: "square", "landscape", or "portrait".
    aspect: String,
    /// Modulation engine: "spatial" (default), "spatialdark", or "trisquare" (5 shapes + Dark Anti-Bloom).
    modulation: String,
    animation: bool,
    profile: String,
    ecc: Option<String>,
    auto_upgrade: bool,
    structured_json: bool,
    compression_level: i32,
    animated_grid_size: u16,
    fps: u8,
    cell_px: u32,
}

impl Default for WasmEncodeOptions {
    fn default() -> Self {
        Self {
            color: true,
            colors: None,
            custom_palette: None,
            aspect: "square".to_owned(),
            modulation: "spatial".to_owned(),
            animation: false,
            profile: "phone".to_owned(),
            ecc: None,
            auto_upgrade: false,
            structured_json: false,
            compression_level: 15,
            animated_grid_size: 108,
            fps: 10,
            cell_px: 6,
        }
    }
}

impl WasmEncodeOptions {
    fn into_config(self) -> EncodeConfig {
        let profile = match self.profile.to_lowercase().as_str() {
            "ultra" => PhysicalProfile::Ultra,
            _ => PhysicalProfile::Phone,
        };
        let ecc = self.ecc.as_deref().map(|s| match s.to_lowercase().as_str() {
            "low" => EccLevel::Low,
            "high" => EccLevel::High,
            _ => EccLevel::Medium,
        });
        let aspect = match self.aspect.to_lowercase().as_str() {
            "landscape" => AspectRatio::Landscape,
            "portrait" => AspectRatio::Portrait,
            _ => AspectRatio::Square,
        };
        let modulation = match self.modulation.to_lowercase().as_str() {
            "spatialdark" | "dark" => ModulationKind::SpatialDark,
            "trisquare" | "tri" | "shapes" => ModulationKind::TriSquare,
            _ => ModulationKind::Spatial,
        };
        let palette = self.colors.and_then(PaletteMode::from_count);
        EncodeConfig {
            color: palette.map(|p| p.is_color()).unwrap_or(self.color),
            palette,
            custom_palette: self.custom_palette,
            aspect,
            modulation,
            animation: self.animation,
            profile,
            ecc,
            auto_upgrade: self.auto_upgrade,
            payload_kind: if self.structured_json {
                PayloadKind::StructuredJson
            } else {
                PayloadKind::RawBytes
            },
            compression_level: self.compression_level,
            dictionary: None,
            animated_grid_size: self.animated_grid_size,
            fps: self.fps,
            cell_px: self.cell_px,
        }
    }
}

fn rgba_slice_to_rgb_image(rgba: &[u8], width: u32, height: u32) -> Result<RgbImage, JsValue> {
    let pixels = (width as usize) * (height as usize);
    let expected = pixels * 4;
    if rgba.len() < expected {
        return Err(JsValue::from_str(&format!(
            "RGBA buffer too short: {} < {}",
            rgba.len(),
            expected
        )));
    }
    let mut rgb = Vec::with_capacity(pixels * 3);
    for chunk in rgba[..expected].chunks_exact(4) {
        rgb.push(chunk[0]);
        rgb.push(chunk[1]);
        rgb.push(chunk[2]);
    }
    RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| JsValue::from_str("failed to construct RgbImage from raw buffer"))
}

#[derive(Serialize)]
struct StaticFrameOutput {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    mode: String,
    grid_size: u16,
    raw_input_bytes: usize,
    compressed_bytes: usize,
    max_static_bytes: usize,
    ecc_level: String,
    blake3_hex: String,
}

#[derive(Serialize)]
struct DecodedStaticOutput {
    payload: Vec<u8>,
    mode: String,
    grid_size: u16,
    ecc_level: String,
    rs_symbols_corrected: usize,
    erasures_used: usize,
    estimated_ber: f64,
    blake3_hex: String,
}

#[derive(Serialize)]
struct StreamMetadata {
    mode: String,
    grid_size: u16,
    source_blocks_k: u16,
    symbol_size: usize,
    fps: u8,
    raw_input_bytes: usize,
    compressed_bytes: usize,
    blake3_hex: String,
}

#[derive(Serialize)]
struct AnimatedFrameOutput {
    droplet_id: u16,
    width: u32,
    height: u32,
    rgba: Vec<u8>,
}

/// Compute BLAKE3 hex digest for ground-truth verification.
#[wasm_bindgen]
pub fn blake3_hex(data: &[u8]) -> String {
    blake3::hash(data).to_hex().to_string()
}

/// Generate a realistic ~25 KB Xray/V2Ray JSON config with ML-KEM-1024 and ML-DSA-65 keys.
#[wasm_bindgen]
pub fn generate_xray_sample_25kb() -> Uint8Array {
    let bytes = generate_realistic_xray_config_25kb(0x2026_0525);
    Uint8Array::from(bytes.as_slice())
}

/// Pack a typed media envelope (`text | image | video | audio | file`) into compact CBOR bytes.
#[wasm_bindgen]
pub fn pack_media_envelope(
    media_type: &str,
    filename: Option<String>,
    mime_type: &str,
    payload: &[u8],
) -> Result<Uint8Array, JsValue> {
    let mt = match media_type.to_lowercase().as_str() {
        "text" => MediaType::Text,
        "image" => MediaType::Image,
        "video" => MediaType::Video,
        "audio" => MediaType::Audio,
        _ => MediaType::File,
    };
    let env = MediaEnvelope {
        media_type: mt,
        filename,
        mime_type: mime_type.to_owned(),
        payload: payload.to_vec(),
    };
    let mut out = Vec::new();
    ciborium::into_writer(&env, &mut out)
        .map_err(|e| JsValue::from_str(&format!("envelope encode failed: {e}")))?;
    Ok(Uint8Array::from(out.as_slice()))
}

/// Unpack a CBOR `MediaEnvelope` into a JS object `{ media_type, filename, mime_type, payload }`.
#[wasm_bindgen]
pub fn unpack_media_envelope(bytes: &[u8]) -> Result<JsValue, JsValue> {
    let env: MediaEnvelope = ciborium::from_reader(bytes)
        .map_err(|e| JsValue::from_str(&format!("envelope decode failed: {e}")))?;
    serde_wasm_bindgen::to_value(&env)
        .map_err(|e| JsValue::from_str(&format!("JS conversion failed: {e}")))
}

/// Estimate capacity, compressed size, and upgrade recommendation for given payload + options.
#[wasm_bindgen]
pub fn estimate_capacity_wasm(payload: &[u8], options: JsValue) -> Result<JsValue, JsValue> {
    let opts: WasmEncodeOptions = if options.is_undefined() || options.is_null() {
        WasmEncodeOptions::default()
    } else {
        serde_wasm_bindgen::from_value(options)
            .map_err(|e| JsValue::from_str(&format!("invalid options: {e}")))?
    };
    let est = estimate_capacity(payload, &opts.into_config())
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    serde_wasm_bindgen::to_value(&est)
        .map_err(|e| JsValue::from_str(&format!("serialize estimate failed: {e}")))
}

/// Encode payload into a static 2D optical code and return RGBA pixels + metadata.
#[wasm_bindgen]
pub fn encode_static_rgba(payload: &[u8], options: JsValue) -> Result<JsValue, JsValue> {
    let opts: WasmEncodeOptions = if options.is_undefined() || options.is_null() {
        WasmEncodeOptions::default()
    } else {
        serde_wasm_bindgen::from_value(options)
            .map_err(|e| JsValue::from_str(&format!("invalid options: {e}")))?
    };
    let res = encode_static(payload, &opts.into_config())
        .map_err(|e| JsValue::from_str(&e.to_string()))?;
    let out = StaticFrameOutput {
        width: res.image.width(),
        height: res.image.height(),
        rgba: rgb_to_rgba_bytes(&res.image),
        mode: res.mode.to_string(),
        grid_size: res.grid_size,
        raw_input_bytes: res.raw_input_bytes,
        compressed_bytes: res.compressed_bytes,
        max_static_bytes: res.max_static_bytes,
        ecc_level: res.ecc_level.to_string(),
        blake3_hex: blake3::hash(payload).to_hex().to_string(),
    };
    serde_wasm_bindgen::to_value(&out)
        .map_err(|e| JsValue::from_str(&format!("serialize static output failed: {e}")))
}

/// Decode a static optical code from an RGBA Canvas buffer.
#[wasm_bindgen]
pub fn decode_static_rgba(rgba: &[u8], width: u32, height: u32) -> Result<JsValue, JsValue> {
    let img = rgba_slice_to_rgb_image(rgba, width, height)?;
    let dec = decode_single_frame(&img, None).map_err(|e| JsValue::from_str(&e.to_string()))?;
    let hash = blake3::hash(&dec.payload).to_hex().to_string();
    let out = DecodedStaticOutput {
        payload: dec.payload,
        mode: dec.metrics.mode.to_string(),
        grid_size: dec.metrics.grid_size,
        ecc_level: dec.metrics.ecc_level.to_string(),
        rs_symbols_corrected: dec.metrics.rs_symbols_corrected,
        erasures_used: dec.metrics.erasures_used,
        estimated_ber: dec.metrics.estimated_ber,
        blake3_hex: hash,
    };
    serde_wasm_bindgen::to_value(&out)
        .map_err(|e| JsValue::from_str(&format!("serialize decode output failed: {e}")))
}

/// Stateful WASM wrapper around `AnimatedStreamEncoder` for live Canvas playback.
#[wasm_bindgen]
pub struct WasmStreamEncoder {
    inner: AnimatedStreamEncoder,
    blake3_hex: String,
}

#[wasm_bindgen]
impl WasmStreamEncoder {
    #[wasm_bindgen(constructor)]
    pub fn new(payload: &[u8], options: JsValue) -> Result<WasmStreamEncoder, JsValue> {
        let mut opts: WasmEncodeOptions = if options.is_undefined() || options.is_null() {
            WasmEncodeOptions::default()
        } else {
            serde_wasm_bindgen::from_value(options)
                .map_err(|e| JsValue::from_str(&format!("invalid options: {e}")))?
        };
        opts.animation = true;
        let inner = encode_stream(payload, &opts.into_config())
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let blake3_hex = blake3::hash(payload).to_hex().to_string();
        Ok(Self { inner, blake3_hex })
    }

    pub fn metadata(&self) -> Result<JsValue, JsValue> {
        let meta = StreamMetadata {
            mode: self.inner.mode().to_string(),
            grid_size: self.inner.grid_size(),
            source_blocks_k: self.inner.source_blocks_k(),
            symbol_size: self.inner.symbol_size(),
            fps: self.inner.fps(),
            raw_input_bytes: self.inner.raw_input_bytes(),
            compressed_bytes: self.inner.compressed_bytes(),
            blake3_hex: self.blake3_hex.clone(),
        };
        serde_wasm_bindgen::to_value(&meta)
            .map_err(|e| JsValue::from_str(&format!("serialize meta failed: {e}")))
    }

    pub fn next_frame_rgba(&mut self) -> Result<JsValue, JsValue> {
        let (droplet_id, img) = self
            .inner
            .next_frame()
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let out = AnimatedFrameOutput {
            droplet_id,
            width: img.width(),
            height: img.height(),
            rgba: rgb_to_rgba_bytes(&img),
        };
        serde_wasm_bindgen::to_value(&out)
            .map_err(|e| JsValue::from_str(&format!("serialize frame failed: {e}")))
    }

    /// Fast zero-serialization droplet render returning raw RGBA bytes directly as a JS `Uint8Array`
    /// plus `[width, height]` via `render_droplet_dims` for locked 40–60 FPS playback.
    pub fn render_droplet_pixels(&self, droplet_id: u16) -> Result<Uint8Array, JsValue> {
        let img = self
            .inner
            .render_droplet(droplet_id)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let rgba = rgb_to_rgba_bytes(&img);
        Ok(Uint8Array::from(rgba.as_slice()))
    }

    pub fn frame_dimensions(&self) -> Result<JsValue, JsValue> {
        let img = self
            .inner
            .render_droplet(0)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        serde_wasm_bindgen::to_value(&(img.width(), img.height()))
            .map_err(|e| JsValue::from_str(&format!("serialize dims failed: {e}")))
    }

    pub fn render_droplet_rgba(&self, droplet_id: u16) -> Result<JsValue, JsValue> {
        let img = self
            .inner
            .render_droplet(droplet_id)
            .map_err(|e| JsValue::from_str(&e.to_string()))?;
        let out = AnimatedFrameOutput {
            droplet_id,
            width: img.width(),
            height: img.height(),
            rgba: rgb_to_rgba_bytes(&img),
        };
        serde_wasm_bindgen::to_value(&out)
            .map_err(|e| JsValue::from_str(&format!("serialize frame failed: {e}")))
    }
}

/// Stateful WASM wrapper around `StreamDecoderSession` for live camera scanning.
#[wasm_bindgen]
pub struct WasmStreamDecoder {
    inner: StreamDecoderSession,
}

fn enhance_color_for_screen(img: &RgbImage, gamma: f32, sat_boost: f32) -> RgbImage {
    let mut out = RgbImage::new(img.width(), img.height());
    // Precompute gamma LUT (0..=255) for speed.
    let mut lut = [0.0f32; 256];
    for i in 0..256 {
        lut[i] = (i as f32 / 255.0).powf(gamma);
    }
    for (x, y, p) in img.enumerate_pixels() {
        let r = lut[p[0] as usize];
        let g = lut[p[1] as usize];
        let b = lut[p[2] as usize];
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        let nr = (luma + (r - luma) * sat_boost).clamp(0.0, 1.0);
        let ng = (luma + (g - luma) * sat_boost).clamp(0.0, 1.0);
        let nb = (luma + (b - luma) * sat_boost).clamp(0.0, 1.0);
        out.put_pixel(
            x,
            y,
            Rgb([(nr * 255.0) as u8, (ng * 255.0) as u8, (nb * 255.0) as u8]),
        );
    }
    out
}

#[derive(Serialize, Deserialize)]
struct PredecodedDropletJs {
    header: FrameHeader,
    symbol_bytes: Vec<u8>,
    metrics: FrameDecodeMetrics,
    used_k1: f64,
}

/// Stateless single-frame animated droplet decoder designed for parallel Web Worker pools.
/// Automatically retries once with screen color enhancement (gamma + saturation) if RS/CRC fails.
#[wasm_bindgen]
pub fn decode_droplet_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    hint: JsValue,
) -> Result<JsValue, JsValue> {
    let img = rgba_slice_to_rgb_image(rgba, width, height)?;
    let parsed_hint: Option<StreamDecodeHint> = if hint.is_undefined() || hint.is_null() {
        None
    } else {
        serde_wasm_bindgen::from_value(hint).ok()
    };

    let res = match decode_animated_droplet(&img, parsed_hint) {
        Ok(d) => Ok(d),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("reed-solomon") || msg.contains("CRC-16") {
                let enhanced = enhance_color_for_screen(&img, 1.45, 1.40);
                decode_animated_droplet(&enhanced, parsed_hint)
            } else {
                Err(e)
            }
        }
    };

    let d = res.map_err(|e| JsValue::from_str(&e.to_string()))?;
    let js_out = PredecodedDropletJs {
        header: d.header,
        symbol_bytes: d.symbol_bytes,
        metrics: d.metrics,
        used_k1: d.used_k1,
    };
    serde_wasm_bindgen::to_value(&js_out)
        .map_err(|e| JsValue::from_str(&format!("serialize droplet failed: {e}")))
}

/// Detailed non-short-circuiting frame diagnostic for Receiver Debug Mode.
#[wasm_bindgen]
pub fn diagnose_frame_rgba(
    rgba: &[u8],
    width: u32,
    height: u32,
    hint: JsValue,
) -> Result<JsValue, JsValue> {
    let img = rgba_slice_to_rgb_image(rgba, width, height)?;
    let parsed_hint: Option<StreamDecodeHint> = if hint.is_undefined() || hint.is_null() {
        None
    } else {
        serde_wasm_bindgen::from_value(hint).ok()
    };
    let diag = diagnose_frame(&img, parsed_hint);
    serde_wasm_bindgen::to_value(&diag)
        .map_err(|e| JsValue::from_str(&format!("serialize diagnostic failed: {e}")))
}

#[wasm_bindgen]
impl WasmStreamDecoder {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Self {
        Self {
            inner: StreamDecoderSession::new(None),
        }
    }

    pub fn reset(&mut self) {
        self.inner = StreamDecoderSession::new(None);
    }

    /// Feed a droplet already decoded on a background worker thread into the Fountain assembler.
    pub fn push_predecoded_droplet(&mut self, droplet_js: JsValue) -> Result<JsValue, JsValue> {
        let d: PredecodedDropletJs = serde_wasm_bindgen::from_value(droplet_js)
            .map_err(|e| JsValue::from_str(&format!("invalid droplet: {e}")))?;
        let native = DecodedDroplet {
            header: d.header,
            symbol_bytes: d.symbol_bytes,
            metrics: d.metrics,
            used_k1: d.used_k1,
        };
        let prog = self.inner.push_predecoded_droplet(&native);
        serde_wasm_bindgen::to_value(&prog)
            .map_err(|e| JsValue::from_str(&format!("serialize progress failed: {e}")))
    }

    pub fn push_frame_rgba(
        &mut self,
        rgba: &[u8],
        width: u32,
        height: u32,
    ) -> Result<JsValue, JsValue> {
        let img = rgba_slice_to_rgb_image(rgba, width, height)?;
        let prev_accepted = self.inner.push_frame(&img);

        // Smart retry on the same cached frame if header was decoded (color/RS failed due to
        // bright screen overexposure / washed-out colors): try gamma + saturation enhancement!
        if !prev_accepted.completed
            && prev_accepted
                .last_error
                .as_deref()
                .map(|e| e.contains("reed-solomon") || e.contains("CRC-16"))
                .unwrap_or(false)
        {
            let enhanced = enhance_color_for_screen(&img, 1.45, 1.40);
            let retry_prog = self.inner.push_frame(&enhanced);
            return serde_wasm_bindgen::to_value(&retry_prog)
                .map_err(|e| JsValue::from_str(&format!("serialize progress failed: {e}")));
        }

        serde_wasm_bindgen::to_value(&prev_accepted)
            .map_err(|e| JsValue::from_str(&format!("serialize progress failed: {e}")))
    }

    pub fn try_finish(&self) -> Option<Uint8Array> {
        self.inner
            .try_finish()
            .map(|bytes| Uint8Array::from(bytes.as_slice()))
    }
}
