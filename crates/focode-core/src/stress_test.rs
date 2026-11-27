use crate::config::{EccLevel, EncodeConfig, OperatingMode, PayloadKind, PhysicalProfile};
use crate::pipeline::{encode_static, encode_stream};
use crate::vision::{decode_single_frame, StreamDecoderSession};
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use base64::Engine;
use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use nalgebra::{Matrix3, Vector3};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde::{Deserialize, Serialize};
use std::time::Instant;

/// Parameters controlling synthetic optical degradations.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpticalDegradationConfig {
    /// 3D perspective rotation around X axis in degrees (up to +/- 20 deg).
    pub tilt_x_deg: f64,
    /// 3D perspective rotation around Y axis in degrees (up to +/- 20 deg).
    pub tilt_y_deg: f64,
    /// Radial barrel/pincushion lens distortion coefficient (-0.15 to +0.15).
    pub barrel_k1: f64,
    /// Optical Gaussian blur sigma (0.8 to 1.4).
    pub blur_sigma: f64,
    /// Rescaling factor (e.g. 0.90 to 1.05).
    pub scale_factor: f64,
    /// Color temperature in Kelvin (3000K warm to 8000K cool).
    pub color_temp_kelvin: f64,
    /// Asymmetric illumination drop across frame (0.0 to 0.40 = 40% drop).
    pub illumination_drop: f64,
    /// Fraction of code area covered by white specular glare (0.03 = 3%).
    pub glare_area_fraction: f64,
    /// Lossy JPEG recompression quality (75 to 85).
    pub jpeg_quality: u8,
}

impl Default for OpticalDegradationConfig {
    fn default() -> Self {
        Self {
            tilt_x_deg: 16.0,
            tilt_y_deg: -14.0,
            barrel_k1: -0.12,
            blur_sigma: 1.0,
            scale_factor: 0.95,
            color_temp_kelvin: 3400.0,
            illumination_drop: 0.38,
            glare_area_fraction: 0.03,
            jpeg_quality: 80,
        }
    }
}

/// One row of the synthetic optical stress-test benchmark report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StressBenchmarkRow {
    pub mode: OperatingMode,
    pub dataset: String,
    pub raw_bytes: usize,
    pub compressed_bytes: usize,
    pub grid_size: u16,
    pub frames_needed: usize,
    pub raw_ber: f64,
    pub erasures_used: usize,
    pub decode_ms_per_frame: f64,
    pub effective_kbps: f64,
    pub passed: bool,
    pub notes: String,
}

fn fill_rand_bytes(rng: &mut StdRng, len: usize) -> Vec<u8> {
    let mut b = vec![0u8; len];
    rng.fill(b.as_mut_slice());
    b
}

/// Generate a realistic ~25 KB Xray/V2Ray JSON configuration including post-quantum
/// ML-KEM-1024 and ML-DSA-65 keys, UUIDs, IPv4/IPv6 addresses, and routing rules.
pub fn generate_realistic_xray_config_25kb(seed: u64) -> Vec<u8> {
    let mut rng = StdRng::seed_from_u64(seed);

    // Real-sized ML-KEM-1024 public key (1568 B) and ML-DSA-65 public key (1952 B).
    let mlkem_pub = STANDARD.encode(fill_rand_bytes(&mut rng, 1568));
    let mldsa_pub = URL_SAFE_NO_PAD.encode(fill_rand_bytes(&mut rng, 1952));
    let mldsa_sig = STANDARD.encode(fill_rand_bytes(&mut rng, 3309));

    let mut outbounds = Vec::new();
    for i in 0..22 {
        let uuid = format!(
            "{:08x}-{:04x}-4{:03x}-8{:03x}-{:012x}",
            rng.gen::<u32>(),
            rng.gen::<u16>(),
            rng.gen::<u16>() & 0x0FFF,
            rng.gen::<u16>() & 0x0FFF,
            rng.gen::<u64>() & 0xFFFF_FFFF_FFFF
        );
        let pub_key = URL_SAFE_NO_PAD.encode(fill_rand_bytes(&mut rng, 32));
        let short_id = hex::encode(fill_rand_bytes(&mut rng, 8));
        outbounds.push(serde_json::json!({
            "tag": format!("proxy-node-{i:02}"),
            "protocol": "vless",
            "settings": {
                "vnext": [{
                    "address": format!("198.51.100.{}", (i % 250) + 1),
                    "port": 443,
                    "users": [{
                        "id": uuid,
                        "encryption": "none",
                        "flow": "xtls-rprx-vision",
                        "level": 0
                    }]
                }]
            },
            "streamSettings": {
                "network": "xhttp",
                "security": "reality",
                "realitySettings": {
                    "show": false,
                    "fingerprint": "chrome",
                    "serverName": format!("edge-{i:02}.cdn-gateway.example.net"),
                    "publicKey": pub_key,
                    "shortId": short_id,
                    "spiderX": format!("/assets/v{i}/bundle.js")
                },
                "xhttpSettings": {
                    "path": format!("/api/v2/stream/{i:02}"),
                    "mode": "auto"
                }
            }
        }));
    }

    let mut rules = Vec::new();
    for i in 0..40 {
        rules.push(serde_json::json!({
            "type": "field",
            "domain": [
                format!("service-{i:02}.internal.example.org"),
                format!("api-{i:02}.cloud-mesh.example.net")
            ],
            "ip": [format!("2001:db8:{i:x}::1")],
            "outboundTag": format!("proxy-node-{:02}", i % 22)
        }));
    }

    let config = serde_json::json!({
        "log": { "loglevel": "warning" },
        "inbounds": [
            {
                "tag": "socks-in",
                "listen": "127.0.0.1",
                "port": 10808,
                "protocol": "socks",
                "settings": { "udp": true },
                "sniffing": { "enabled": true, "destOverride": ["http", "tls", "quic"] }
            },
            {
                "tag": "http-in",
                "listen": "127.0.0.1",
                "port": 10809,
                "protocol": "http"
            }
        ],
        "pqc": {
            "mlkem1024": mlkem_pub,
            "mldsa65": mldsa_pub,
            "dsaSignature": mldsa_sig
        },
        "outbounds": outbounds,
        "routing": {
            "domainStrategy": "IPIfNonMatch",
            "rules": rules
        }
    });

    serde_json::to_vec(&config).expect("valid JSON")
}

/// Generate a high-entropy incompressible 25 KB random binary payload.
pub fn generate_random_binary_25kb(seed: u64) -> Vec<u8> {
    let mut rng = StdRng::seed_from_u64(seed);
    let mut data = vec![0u8; 25 * 1024];
    rng.fill(data.as_mut_slice());
    data
}

/// Apply all synthetic optical degradations to a rendered code image:
/// 3D perspective tilt, barrel/pincushion lens distortion, Gaussian blur + rescaling,
/// color temperature shift, 40% asymmetric illumination gradient, 3% white specular glare,
/// and lossy JPEG 4:2:0 recompression.
pub fn apply_optical_degradation(
    src: &RgbImage,
    cfg: &OpticalDegradationConfig,
    seed: u64,
) -> RgbImage {
    let mut rng = StdRng::seed_from_u64(seed);
    let sw = src.width() as f64;
    let sh = src.height() as f64;

    // Add generous outer margin so 20° 3D tilt + k1=+0.15 pincushion never clip corner finders.
    let pad = (sw.max(sh) * 0.30).ceil();
    let out_w = ((sw + 2.0 * pad) * cfg.scale_factor).round().max(64.0) as u32;
    let out_h = ((sh + 2.0 * pad) * cfg.scale_factor).round().max(64.0) as u32;

    // Build 3D perspective rotation matrix (tilt_x, tilt_y) around image center.
    let ax = cfg.tilt_x_deg.to_radians();
    let ay = cfg.tilt_y_deg.to_radians();
    let rx = Matrix3::new(
        1.0, 0.0, 0.0,
        0.0, ax.cos(), -ax.sin(),
        0.0, ax.sin(), ax.cos(),
    );
    let ry = Matrix3::new(
        ay.cos(), 0.0, ay.sin(),
        0.0, 1.0, 0.0,
        -ay.sin(), 0.0, ay.cos(),
    );
    let rot = ry * rx;
    let focal = sw.max(sh) * 2.2;

    // Forward-to-inverse homography for planar tilt at z = focal.
    let h_fwd = Matrix3::new(
        rot[(0, 0)], rot[(0, 1)], 0.0,
        rot[(1, 0)], rot[(1, 1)], 0.0,
        rot[(2, 0)] / focal, rot[(2, 1)] / focal, 1.0,
    );
    let h_inv = h_fwd.try_inverse().unwrap_or_else(Matrix3::identity);

    // Color temperature RGB gain multipliers (approximate Planckian locus for 3000K..8000K).
    let (r_gain, g_gain, b_gain) = color_temp_gains(cfg.color_temp_kelvin);

    // Randomize glare center inside the code area (avoiding exact corner finders).
    let glare_cx = rng.gen_range(0.22..0.78) * out_w as f64;
    let glare_cy = rng.gen_range(0.22..0.78) * out_h as f64;
    let code_area = (sw * cfg.scale_factor) * (sh * cfg.scale_factor);
    let glare_radius = ((cfg.glare_area_fraction * code_area) / std::f64::consts::PI).sqrt();

    let mut warped = RgbImage::from_pixel(out_w, out_h, Rgb([235, 235, 235]));
    let cx_out = out_w as f64 * 0.5;
    let cy_out = out_h as f64 * 0.5;
    let cx_src = sw * 0.5;
    let cy_src = sh * 0.5;
    // Standard Brown-Conrady normalization by half-diagonal so corners sit at r = 1.0.
    let norm_r = (sw.hypot(sh) * 0.5 * cfg.scale_factor).max(1.0);

    for oy in 0..out_h {
        let dy_o = oy as f64 - cy_out;
        for ox in 0..out_w {
            let dx_o = ox as f64 - cx_out;

            // Inverse barrel/pincushion distortion in normalized coordinates.
            let nx = dx_o / norm_r;
            let ny = dy_o / norm_r;
            let r2 = nx * nx + ny * ny;
            let radial = 1.0 - cfg.barrel_k1 * r2;
            let ux = (dx_o * radial) / cfg.scale_factor;
            let uy = (dy_o * radial) / cfg.scale_factor;

            // Inverse 3D perspective homography.
            let v = h_inv * Vector3::new(ux, uy, 1.0);
            let sx = v[0] / v[2] + cx_src;
            let sy = v[1] / v[2] + cy_src;

            let mut rgb = if sx >= 0.0 && sy >= 0.0 && sx < sw - 1.0 && sy < sh - 1.0 {
                sample_bilinear_f64(src, sx, sy)
            } else {
                [240.0, 240.0, 240.0]
            };

            // Asymmetric illumination gradient (up to 40% drop from left-top to right-bottom).
            let grad_t = 0.5 * (ox as f64 / out_w as f64 + oy as f64 / out_h as f64);
            let illum = 1.0 - cfg.illumination_drop * grad_t;

            // Apply color temperature shift + illumination gradient.
            rgb[0] *= illum * r_gain;
            rgb[1] *= illum * g_gain;
            rgb[2] *= illum * b_gain;

            // Apply 3% area white specular glare spot with soft Gaussian shoulder.
            if glare_radius > 1.0 {
                let gd = ((ox as f64 - glare_cx).powi(2) + (oy as f64 - glare_cy).powi(2)).sqrt();
                if gd < glare_radius * 1.4 {
                    let alpha = (-(gd / glare_radius).powi(2) * 1.6).exp().clamp(0.0, 1.0);
                    rgb[0] = rgb[0] * (1.0 - alpha) + 255.0 * alpha;
                    rgb[1] = rgb[1] * (1.0 - alpha) + 255.0 * alpha;
                    rgb[2] = rgb[2] * (1.0 - alpha) + 255.0 * alpha;
                }
            }

            warped.put_pixel(
                ox,
                oy,
                Rgb([
                    rgb[0].clamp(0.0, 255.0) as u8,
                    rgb[1].clamp(0.0, 255.0) as u8,
                    rgb[2].clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }

    // Optical Gaussian blur (separable 1D passes).
    let blurred = if cfg.blur_sigma > 0.05 {
        gaussian_blur_rgb(&warped, cfg.blur_sigma)
    } else {
        warped
    };

    // Lossy JPEG recompression (tests 4:2:0 chroma subsampling).
    jpeg_roundtrip(&blurred, cfg.jpeg_quality)
}

/// Alpha-blend two frames 50/50 to simulate camera Rolling Shutter / display refresh ghosting.
pub fn alpha_blend_50_50(a: &RgbImage, b: &RgbImage) -> RgbImage {
    let w = a.width().min(b.width());
    let h = a.height().min(b.height());
    let mut out = RgbImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let pa = a.get_pixel(x, y).0;
            let pb = b.get_pixel(x, y).0;
            out.put_pixel(
                x,
                y,
                Rgb([
                    ((pa[0] as u16 + pb[0] as u16) / 2) as u8,
                    ((pa[1] as u16 + pb[1] as u16) / 2) as u8,
                    ((pa[2] as u16 + pb[2] as u16) / 2) as u8,
                ]),
            );
        }
    }
    out
}

fn color_temp_gains(kelvin: f64) -> (f64, f64, f64) {
    let t = ((kelvin - 3000.0) / 5000.0).clamp(0.0, 1.0);
    // 3000K: warm (R=1.08, G=0.96, B=0.76); 8000K: cool (R=0.84, G=0.96, B=1.10)
    let r = 1.08 * (1.0 - t) + 0.84 * t;
    let g = 0.96;
    let b = 0.76 * (1.0 - t) + 1.10 * t;
    (r, g, b)
}

fn sample_bilinear_f64(img: &RgbImage, x: f64, y: f64) -> [f64; 3] {
    let x0 = x.floor() as u32;
    let y0 = y.floor() as u32;
    let x1 = (x0 + 1).min(img.width() - 1);
    let y1 = (y0 + 1).min(img.height() - 1);
    let fx = x - x0 as f64;
    let fy = y - y0 as f64;

    let p00 = img.get_pixel(x0, y0).0;
    let p10 = img.get_pixel(x1, y0).0;
    let p01 = img.get_pixel(x0, y1).0;
    let p11 = img.get_pixel(x1, y1).0;

    let mut out = [0.0f64; 3];
    for c in 0..3 {
        let top = p00[c] as f64 + (p10[c] as f64 - p00[c] as f64) * fx;
        let bot = p01[c] as f64 + (p11[c] as f64 - p01[c] as f64) * fx;
        out[c] = top + (bot - top) * fy;
    }
    out
}

fn gaussian_blur_rgb(img: &RgbImage, sigma: f64) -> RgbImage {
    let rad = (sigma * 2.5).ceil() as i32;
    let mut kernel = Vec::with_capacity((2 * rad + 1) as usize);
    let mut sum = 0.0f64;
    for i in -rad..=rad {
        let w = (-(i * i) as f64 / (2.0 * sigma * sigma)).exp();
        kernel.push(w);
        sum += w;
    }
    for w in &mut kernel {
        *w /= sum;
    }

    let w = img.width() as i32;
    let h = img.height() as i32;
    let mut tmp = vec![[0.0f64; 3]; (w * h) as usize];

    // Horizontal pass.
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f64; 3];
            for k in -rad..=rad {
                let sx = (x + k).clamp(0, w - 1) as u32;
                let p = img.get_pixel(sx, y as u32).0;
                let kw = kernel[(k + rad) as usize];
                acc[0] += p[0] as f64 * kw;
                acc[1] += p[1] as f64 * kw;
                acc[2] += p[2] as f64 * kw;
            }
            tmp[(y * w + x) as usize] = acc;
        }
    }

    // Vertical pass.
    let mut out = RgbImage::new(img.width(), img.height());
    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0f64; 3];
            for k in -rad..=rad {
                let sy = (y + k).clamp(0, h - 1);
                let p = tmp[(sy * w + x) as usize];
                let kw = kernel[(k + rad) as usize];
                acc[0] += p[0] * kw;
                acc[1] += p[1] * kw;
                acc[2] += p[2] * kw;
            }
            out.put_pixel(
                x as u32,
                y as u32,
                Rgb([
                    acc[0].clamp(0.0, 255.0) as u8,
                    acc[1].clamp(0.0, 255.0) as u8,
                    acc[2].clamp(0.0, 255.0) as u8,
                ]),
            );
        }
    }
    out
}

fn jpeg_roundtrip(img: &RgbImage, quality: u8) -> RgbImage {
    let mut buf = Vec::new();
    let mut enc = JpegEncoder::new_with_quality(&mut buf, quality);
    enc.encode(
        img.as_raw(),
        img.width(),
        img.height(),
        image::ExtendedColorType::Rgb8,
    )
    .expect("JPEG encode");
    image::load_from_memory(&buf)
        .expect("JPEG decode")
        .to_rgb8()
}

/// Run the full 4-mode Synthetic Optical Stress-Test Harness on both the realistic
/// 25 KB Xray/V2Ray PQC JSON config and the 25 KB incompressible random binary file.
pub fn run_full_stress_suite() -> Vec<StressBenchmarkRow> {
    let xray_json = generate_realistic_xray_config_25kb(0x2026_0525);
    let rand_bin = generate_random_binary_25kb(0xCAFE_F0C0);

    let mut rows = Vec::new();

    // 1. MONO_STATIC (ULTRA profile fits ~12.7 KB compressed; 25 KB Xray JSON compresses to ~8 KB!)
    rows.push(run_static_case(
        "Xray-25KB-PQC-JSON",
        &xray_json,
        PayloadKind::StructuredJson,
        false,
        PhysicalProfile::Ultra,
        OpticalDegradationConfig {
            tilt_x_deg: 18.0,
            tilt_y_deg: -15.0,
            barrel_k1: -0.14,
            blur_sigma: 1.1,
            scale_factor: 0.96,
            color_temp_kelvin: 3200.0,
            illumination_drop: 0.40,
            glare_area_fraction: 0.03,
            jpeg_quality: 78,
        },
        101,
    ));

    // 2. COLOR_STATIC (PHONE profile fits ~14 KB compressed; 25 KB Xray JSON compresses to ~8 KB!)
    rows.push(run_static_case(
        "Xray-25KB-PQC-JSON",
        &xray_json,
        PayloadKind::StructuredJson,
        true,
        PhysicalProfile::Phone,
        OpticalDegradationConfig {
            tilt_x_deg: -16.0,
            tilt_y_deg: 18.0,
            barrel_k1: 0.13,
            blur_sigma: 0.95,
            scale_factor: 0.96,
            color_temp_kelvin: 7600.0,
            illumination_drop: 0.38,
            glare_area_fraction: 0.03,
            jpeg_quality: 82,
        },
        202,
    ));

    // 3. COLOR_STATIC on 25 KB incompressible random binary (ULTRA profile fits ~37 KB!)
    rows.push(run_static_case(
        "Random-25KB-Binary",
        &rand_bin,
        PayloadKind::RawBytes,
        true,
        PhysicalProfile::Ultra,
        OpticalDegradationConfig {
            tilt_x_deg: 14.0,
            tilt_y_deg: 12.0,
            barrel_k1: -0.12,
            blur_sigma: 0.90,
            scale_factor: 0.98,
            color_temp_kelvin: 3500.0,
            illumination_drop: 0.35,
            glare_area_fraction: 0.03,
            jpeg_quality: 82,
        },
        303,
    ));

    // 4. MONO_ANIMATED on 25 KB Xray JSON (with 30% frame drop + 25% rolling shutter 50/50 blend + mid-stream start)
    rows.push(run_animated_case(
        "Xray-25KB-PQC-JSON",
        &xray_json,
        PayloadKind::StructuredJson,
        false,
        12,
        OpticalDegradationConfig {
            tilt_x_deg: 19.0,
            tilt_y_deg: -16.0,
            barrel_k1: -0.15,
            blur_sigma: 1.2,
            scale_factor: 0.94,
            color_temp_kelvin: 3000.0,
            illumination_drop: 0.40,
            glare_area_fraction: 0.03,
            jpeg_quality: 76,
        },
        404,
    ));

    // 5. MONO_ANIMATED on 25 KB Random Binary
    rows.push(run_animated_case(
        "Random-25KB-Binary",
        &rand_bin,
        PayloadKind::RawBytes,
        false,
        12,
        OpticalDegradationConfig {
            tilt_x_deg: -17.0,
            tilt_y_deg: 15.0,
            barrel_k1: 0.14,
            blur_sigma: 1.1,
            scale_factor: 0.95,
            color_temp_kelvin: 7800.0,
            illumination_drop: 0.38,
            glare_area_fraction: 0.03,
            jpeg_quality: 78,
        },
        505,
    ));

    // 6. COLOR_ANIMATED on 25 KB Xray JSON
    rows.push(run_animated_case(
        "Xray-25KB-PQC-JSON",
        &xray_json,
        PayloadKind::StructuredJson,
        true,
        10,
        OpticalDegradationConfig {
            tilt_x_deg: 18.0,
            tilt_y_deg: 16.0,
            barrel_k1: -0.14,
            blur_sigma: 1.0,
            scale_factor: 0.95,
            color_temp_kelvin: 3300.0,
            illumination_drop: 0.38,
            glare_area_fraction: 0.03,
            jpeg_quality: 80,
        },
        606,
    ));

    // 7. COLOR_ANIMATED on 25 KB Random Binary
    rows.push(run_animated_case(
        "Random-25KB-Binary",
        &rand_bin,
        PayloadKind::RawBytes,
        true,
        10,
        OpticalDegradationConfig {
            tilt_x_deg: -15.0,
            tilt_y_deg: -18.0,
            barrel_k1: 0.15,
            blur_sigma: 1.0,
            scale_factor: 0.95,
            color_temp_kelvin: 8000.0,
            illumination_drop: 0.40,
            glare_area_fraction: 0.03,
            jpeg_quality: 80,
        },
        707,
    ));

    rows
}

fn run_static_case(
    dataset: &str,
    payload: &[u8],
    kind: PayloadKind,
    color: bool,
    profile: PhysicalProfile,
    deg: OpticalDegradationConfig,
    seed: u64,
) -> StressBenchmarkRow {
    let mode = OperatingMode::from_flags(color, false);
    let cfg = EncodeConfig {
        color,
        palette: None,
        custom_palette: None,
        aspect: crate::config::AspectRatio::Square,
        modulation: crate::config::ModulationKind::Spatial,
        animation: false,
        profile,
        ecc: Some(EccLevel::Medium),
        auto_upgrade: false,
        payload_kind: kind,
        compression_level: 19,
        dictionary: None,
        animated_grid_size: 108,
        fps: 10,
        cell_px: 6,
    };

    let enc = match encode_static(payload, &cfg) {
        Ok(e) => e,
        Err(e) => {
            return StressBenchmarkRow {
                mode,
                dataset: dataset.to_owned(),
                raw_bytes: payload.len(),
                compressed_bytes: 0,
                grid_size: 0,
                frames_needed: 1,
                raw_ber: 1.0,
                erasures_used: 0,
                decode_ms_per_frame: 0.0,
                effective_kbps: 0.0,
                passed: false,
                notes: format!("encode failed: {e}"),
            };
        }
    };

    let degraded = apply_optical_degradation(&enc.image, &deg, seed);
    let t0 = Instant::now();
    let res = decode_single_frame(&degraded, None);
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    match res {
        Ok(dec) => {
            let exact = verify_payload_equal(payload, &dec.payload, kind);
            let kbps = (payload.len() as f64 / 1024.0) / (elapsed_ms / 1000.0).max(1e-4);
            StressBenchmarkRow {
                mode,
                dataset: dataset.to_owned(),
                raw_bytes: payload.len(),
                compressed_bytes: enc.compressed_bytes,
                grid_size: enc.grid_size,
                frames_needed: 1,
                raw_ber: dec.metrics.estimated_ber,
                erasures_used: dec.metrics.erasures_used,
                decode_ms_per_frame: elapsed_ms,
                effective_kbps: kbps,
                passed: exact,
                notes: if exact {
                    format!("profile={profile}, RS_corr={}", dec.metrics.rs_symbols_corrected)
                } else {
                    "payload mismatch!".into()
                },
            }
        }
        Err(e) => StressBenchmarkRow {
            mode,
            dataset: dataset.to_owned(),
            raw_bytes: payload.len(),
            compressed_bytes: enc.compressed_bytes,
            grid_size: enc.grid_size,
            frames_needed: 1,
            raw_ber: 1.0,
            erasures_used: 0,
            decode_ms_per_frame: elapsed_ms,
            effective_kbps: 0.0,
            passed: false,
            notes: format!("decode failed: {e}"),
        },
    }
}

fn run_animated_case(
    dataset: &str,
    payload: &[u8],
    kind: PayloadKind,
    color: bool,
    fps: u8,
    deg: OpticalDegradationConfig,
    seed: u64,
) -> StressBenchmarkRow {
    let mode = OperatingMode::from_flags(color, true);
    let cfg = EncodeConfig {
        color,
        palette: None,
        custom_palette: None,
        aspect: crate::config::AspectRatio::Square,
        modulation: crate::config::ModulationKind::Spatial,
        animation: true,
        profile: PhysicalProfile::Phone,
        ecc: Some(EccLevel::Low),
        auto_upgrade: false,
        payload_kind: kind,
        compression_level: 19,
        dictionary: None,
        animated_grid_size: 108,
        fps,
        cell_px: 7,
    };

    let enc = match encode_stream(payload, &cfg) {
        Ok(e) => e,
        Err(e) => {
            return StressBenchmarkRow {
                mode,
                dataset: dataset.to_owned(),
                raw_bytes: payload.len(),
                compressed_bytes: 0,
                grid_size: 0,
                frames_needed: 0,
                raw_ber: 1.0,
                erasures_used: 0,
                decode_ms_per_frame: 0.0,
                effective_kbps: 0.0,
                passed: false,
                notes: format!("encode_stream failed: {e}"),
            };
        }
    };

    let mut rng = StdRng::seed_from_u64(seed ^ 0x9999);
    // Start scanning mid-stream at a random droplet offset!
    let start_id = rng.gen_range(5u16..35u16);
    let mut session = StreamDecoderSession::new(None);

    let mut total_decode_ms = 0.0f64;
    let mut frames_sent_in_stream = 0usize;
    let mut frames_decoded_attempts = 0usize;
    let mut blended_count = 0usize;
    let mut dropped_count = 0usize;
    let mut last_progress = None;

    let max_stream_steps = (enc.source_blocks_k() as usize) * 5 + 30;
    let mut prev_clean: Option<RgbImage> = None;

    for step in 0..max_stream_steps {
        let id = start_id.wrapping_add(step as u16);
        frames_sent_in_stream += 1;

        // Simulate 30% random frame drops.
        if rng.gen::<f64>() < 0.30 {
            dropped_count += 1;
            continue;
        }

        let clean = enc.render_droplet(id).expect("render droplet");
        // Simulate 25% frames suffering 50/50 Rolling Shutter alpha blending with adjacent frame.
        let frame_for_optics = if let Some(prev) = &prev_clean {
            if rng.gen::<f64>() < 0.25 {
                blended_count += 1;
                alpha_blend_50_50(prev, &clean)
            } else {
                clean.clone()
            }
        } else {
            clean.clone()
        };
        prev_clean = Some(clean);

        let degraded = apply_optical_degradation(&frame_for_optics, &deg, seed + step as u64);

        let t0 = Instant::now();
        let prog = session.push_frame(&degraded);
        total_decode_ms += t0.elapsed().as_secs_f64() * 1000.0;
        frames_decoded_attempts += 1;
        let done = prog.completed;
        last_progress = Some(prog);
        if done {
            break;
        }
    }

    let avg_ms = total_decode_ms / frames_decoded_attempts.max(1) as f64;
    let stream_secs = frames_sent_in_stream as f64 / fps as f64;
    let eff_kbps = (payload.len() as f64 / 1024.0) / stream_secs.max(1e-3);

    if let Some(recovered) = session.try_finish() {
        let exact = verify_payload_equal(payload, &recovered, kind);
        let prog = last_progress.unwrap();
        let raw_ber = if prog.total_raw_bytes_checked > 0 {
            (prog.total_rs_corrected as f64 * 1.5) / (prog.total_raw_bytes_checked as f64 * 8.0)
        } else {
            0.0
        };
        StressBenchmarkRow {
            mode,
            dataset: dataset.to_owned(),
            raw_bytes: payload.len(),
            compressed_bytes: enc.compressed_bytes(),
            grid_size: enc.grid_size(),
            frames_needed: prog.frames_accepted,
            raw_ber,
            erasures_used: prog.total_erasures_used,
            decode_ms_per_frame: avg_ms,
            effective_kbps: eff_kbps,
            passed: exact,
            notes: format!(
                "K={}, start={start_id}, drops={dropped_count}, blends={blended_count}, rej={}",
                enc.source_blocks_k(),
                prog.frames_rejected
            ),
        }
    } else {
        let prog = last_progress.unwrap();
        StressBenchmarkRow {
            mode,
            dataset: dataset.to_owned(),
            raw_bytes: payload.len(),
            compressed_bytes: enc.compressed_bytes(),
            grid_size: enc.grid_size(),
            frames_needed: prog.frames_accepted,
            raw_ber: 1.0,
            erasures_used: prog.total_erasures_used,
            decode_ms_per_frame: avg_ms,
            effective_kbps: 0.0,
            passed: false,
            notes: format!(
                "incomplete: {}/{} droplets, err={:?}",
                prog.unique_droplets, prog.required_blocks_k, prog.last_error
            ),
        }
    }
}

fn verify_payload_equal(expected: &[u8], actual: &[u8], kind: PayloadKind) -> bool {
    match kind {
        PayloadKind::RawBytes => expected == actual,
        PayloadKind::StructuredJson => {
            let v1: serde_json::Value = match serde_json::from_slice(expected) {
                Ok(v) => v,
                Err(_) => return false,
            };
            let v2: serde_json::Value = match serde_json::from_slice(actual) {
                Ok(v) => v,
                Err(_) => return false,
            };
            v1 == v2
        }
    }
}

/// Format the stress-test benchmark rows into a Markdown table.
pub fn format_benchmark_table(rows: &[StressBenchmarkRow]) -> String {
    let mut s = String::new();
    s.push_str("| Mode | Dataset | Raw (B) | Comp (B) | Grid | Frames | Pre-ECC BER | Erasures | Decode (ms/f) | Eff (KB/s) | Status | Notes |\n");
    s.push_str("|------|---------|--------:|---------:|-----:|-------:|------------:|---------:|--------------:|-----------:|:------:|-------|\n");
    for r in rows {
        s.push_str(&format!(
            "| {} | {} | {} | {} | {}x{} | {} | {:.4}% | {} | {:.1} | {:.1} | {} | {} |\n",
            r.mode,
            r.dataset,
            r.raw_bytes,
            r.compressed_bytes,
            r.grid_size,
            r.grid_size,
            r.frames_needed,
            r.raw_ber * 100.0,
            r.erasures_used,
            r.decode_ms_per_frame,
            r.effective_kbps,
            if r.passed { "PASS" } else { "FAIL" },
            r.notes,
        ));
    }
    s
}
