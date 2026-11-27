use crate::config::{AspectRatio, EccLevel, PaletteMode};
use crate::ecc::{
    decode_interleaved, diagnose_interleaved_blocks, rs_max_data_bytes, scramble_bytes,
    spatial_permutation,
};
use crate::error::{FocodeError, Result};
use crate::layout::{palette_rgb, CellRole, FrameHeader, FrameLayout};
use image::{Rgb, RgbImage};
use serde::Serialize;

/// Compact 2-cell dark quiet zone (1-cell white finder halo + 1-cell black outer border).
pub const TRISQUARE_QUIET_ZONE: u32 = 2;

/// Return `(states_per_cell, group_cells, bits_per_group)` for TriSquare modulation:
/// State 0 = Empty/Black (`pal[0]`).
/// States `1 ..= (C-1)*5` = `(lit_color in 0..C-1) * 5 + (shape in 0..5)`
/// where shapes are: `0 = Full Square ■`, `1 = TL ◤`, `2 = TR ◥`, `3 = BL ◣`, `4 = BR ◢`.
#[inline]
pub fn trisquare_packing(palette: PaletteMode) -> (usize, usize, usize) {
    match palette {
        // 1 + 1*5 = 6 states -> 6^4 = 1296 >= 1024 = 2^10 (2.50 bits/cell)
        PaletteMode::Colors2 => (6, 4, 10),
        // 1 + 2*5 = 11 states -> 11^3 = 1331 >= 1024 = 2^10 (3.33 bits/cell)
        PaletteMode::Colors3 => (11, 3, 10),
        // 1 + 3*5 = 16 states -> 16^1 = 16 = 2^4 (4.00 bits/cell exact!)
        PaletteMode::Colors4 => (16, 1, 4),
        // 1 + 4*5 = 21 states -> 21^3 = 9261 >= 8192 = 2^13 (4.33 bits/cell)
        PaletteMode::Colors5 => (21, 3, 13),
        // 1 + 5*5 = 26 states -> 26^2 = 676 >= 512 = 2^9 (4.50 bits/cell)
        PaletteMode::Colors6 => (26, 2, 9),
        // 1 + 1 (Blue full square only) + 6*5 = 32 states -> 32^1 = 32 = 2^5 (5.00 bits/cell exact, zero multi-cell carry!)
        PaletteMode::Colors8 => (32, 1, 5),
    }
}

/// Net data bits carried by `num_cells` data cells under TriSquare modulation.
#[inline]
pub fn trisquare_bits_for_cells(palette: PaletteMode, num_cells: usize) -> usize {
    let (_, group_cells, bits_per_group) = trisquare_packing(palette);
    (num_cells / group_cells) * bits_per_group
}

/// Raw byte capacity of a TriSquare frame before Reed-Solomon ECC.
pub fn trisquare_raw_byte_capacity(layout: &FrameLayout) -> usize {
    trisquare_bits_for_cells(layout.palette, layout.data_cells.len()) / 8
}

/// Net payload byte capacity of a TriSquare frame after Reed-Solomon ECC.
pub fn trisquare_net_payload_capacity(layout: &FrameLayout, ecc: EccLevel) -> usize {
    rs_max_data_bytes(trisquare_raw_byte_capacity(layout), ecc)
}

/// Net animated droplet symbol capacity (subtracts 2 bytes for `frame_crc16`).
pub fn trisquare_animated_symbol_capacity(layout: &FrameLayout, ecc: EccLevel) -> usize {
    trisquare_net_payload_capacity(layout, ecc).saturating_sub(2)
}

/// Choose the smallest valid static grid size `N` (multiple of 4 in `48..=max_n`) that fits `net_bytes`.
pub fn select_trisquare_static_grid(
    net_bytes: usize,
    palette: PaletteMode,
    aspect: AspectRatio,
    ecc: EccLevel,
    max_n: u16,
) -> Option<FrameLayout> {
    let max_layout = FrameLayout::build_with_options(max_n, palette, aspect);
    if trisquare_net_payload_capacity(&max_layout, ecc) < net_bytes {
        return None;
    }
    let mut lo = 12u16; // 48 / 4
    let mut hi = max_n / 4;
    let mut best = max_layout;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let n = mid * 4;
        let cand = FrameLayout::build_with_options(n, palette, aspect);
        if trisquare_net_payload_capacity(&cand, ecc) >= net_bytes {
            best = cand;
            if mid == 12 {
                break;
            }
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    Some(best)
}

/// Evaluate whether normalized inner coordinate `(nu, nv) in [0, 1]^2` is lit for `shape in 0..5`.
/// - `0`: Full Square `■`
/// - `1`: Top-Left diagonal half `◤` (`nu + nv <= 1.0`)
/// - `2`: Top-Right diagonal half `◥` (`(1 - nu) + nv <= 1.0`)
/// - `3`: Bottom-Left diagonal half `◣` (`nu + (1 - nv) <= 1.0`)
/// - `4`: Bottom-Right diagonal half `◢` (`(1 - nu) + (1 - nv) <= 1.0`)
#[inline]
fn eval_trisquare_shape(shape: usize, nu: f32, nv: f32) -> bool {
    match shape {
        0 => true,
        1 => nu + nv <= 1.02,
        2 => (1.0 - nu) + nv <= 1.02,
        3 => nu + (1.0 - nv) <= 1.02,
        _ => (1.0 - nu) + (1.0 - nv) <= 1.02,
    }
}

/// Render a TriSquare frame (5 shapes × 2/3/4/6/8 colors, pure black Anti-Bloom background + 1px gap).
pub fn render_trisquare_frame(
    layout: &FrameLayout,
    header: &FrameHeader,
    rs_interleaved_bytes: &[u8],
    frame_id: u32,
    cell_px: u32,
    custom_palette: Option<&[[u8; 3]]>,
) -> Result<RgbImage> {
    let cap = trisquare_raw_byte_capacity(layout);
    if rs_interleaved_bytes.len() > cap {
        return Err(FocodeError::Layout(format!(
            "encoded bytes {} exceed TriSquare raw capacity {}",
            rs_interleaved_bytes.len(),
            cap
        )));
    }

    // Minimum 8 px per cell so diagonal triangles + 1px dark anti-bloom gap are razor crisp.
    let cell_px = cell_px.max(8);
    let w = layout.grid_w as usize;
    let h = layout.grid_h as usize;
    let header_cw = header.encode_rs()?;

    let mut buf = vec![0u8; cap];
    buf[..rs_interleaved_bytes.len()].copy_from_slice(rs_interleaved_bytes);
    scramble_bytes(&mut buf, frame_id);

    let default_pal = palette_rgb(layout.palette);
    let color_count = layout.palette.color_count();
    let pal: &[[u8; 3]] = match custom_palette {
        Some(cp) if cp.len() >= color_count => &cp[..color_count],
        _ => default_pal,
    };

    // Pack bit groups into cell states (0 = empty/black, 1..=(C-1)*5 = lit color + shape).
    let (states, group_cells, bits_per_group) = trisquare_packing(layout.palette);
    let num_cells = layout.data_cells.len();
    let num_groups = num_cells / group_cells;
    let total_bits = buf.len() * 8;
    let get_bit = |bit_pos: usize| -> u8 {
        if bit_pos < total_bits {
            (buf[bit_pos / 8] >> (7 - (bit_pos % 8))) & 1
        } else {
            0
        }
    };

    let mut cell_states = vec![0u8; w * h];
    let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
    for (logical_g, &phys_g) in group_perm.iter().enumerate() {
        let bit_base = logical_g * bits_per_group;
        let mut val = 0usize;
        for k in 0..bits_per_group {
            val = (val << 1) | (get_bit(bit_base + k) as usize);
        }
        let mut digits = [0u8; 4];
        let mut tmp = val;
        for d in (0..group_cells).rev() {
            digits[d] = (tmp % states) as u8;
            tmp /= states;
        }
        for sym_k in 0..group_cells {
            let (x, y) = layout.data_cells[phys_g * group_cells + sym_k];
            cell_states[y as usize * w + x as usize] = digits[sym_k];
        }
    }

    // Pure black Anti-Bloom background + compact 2-cell quiet zone.
    let qz = TRISQUARE_QUIET_ZONE;
    let img_w = (layout.grid_w as u32 + 2 * qz) * cell_px;
    let img_h = (layout.grid_h as u32 + 2 * qz) * cell_px;
    let mut img = RgbImage::from_pixel(img_w, img_h, Rgb([0, 0, 0]));

    // 1-cell white halo around each 7x7 corner finder for rock-solid dark-mode detection.
    let finder_origins: [(i32, i32); 4] = [
        (0, 0),
        (layout.grid_w as i32 - 7, 0),
        (0, layout.grid_h as i32 - 7),
        (layout.grid_w as i32 - 7, layout.grid_h as i32 - 7),
    ];
    for &(fx, fy) in &finder_origins {
        for gy in (fy - 1)..=(fy + 7) {
            let py0 = ((gy + qz as i32) as u32) * cell_px;
            for gx in (fx - 1)..=(fx + 7) {
                let px0 = ((gx + qz as i32) as u32) * cell_px;
                for dy in 0..cell_px {
                    for dx in 0..cell_px {
                        img.put_pixel(px0 + dx, py0 + dy, Rgb([255, 255, 255]));
                    }
                }
            }
        }
    }

    let inset = 1u32; // 1px pure-black Anti-Bloom gap around every data cell & color patch
    let inner_px = (cell_px - 2 * inset) as f32;

    for y in 0..layout.grid_h {
        let py0 = (y as u32 + qz) * cell_px;
        for x in 0..layout.grid_w {
            let px0 = (x as u32 + qz) * cell_px;
            let idx = y as usize * w + x as usize;
            match layout.roles[idx] {
                CellRole::FinderBlack | CellRole::AlignmentBlack => {
                    let c = Rgb([0, 0, 0]);
                    for dy in 0..cell_px {
                        for dx in 0..cell_px {
                            img.put_pixel(px0 + dx, py0 + dy, c);
                        }
                    }
                }
                CellRole::FinderWhite | CellRole::AlignmentWhite => {
                    let c = Rgb([255, 255, 255]);
                    for dy in 0..cell_px {
                        for dx in 0..cell_px {
                            img.put_pixel(px0 + dx, py0 + dy, c);
                        }
                    }
                }
                CellRole::Header(bit_idx) => {
                    let b = (header_cw[(bit_idx / 8) as usize] >> (7 - (bit_idx % 8))) & 1;
                    let c = if b == 0 {
                        Rgb([0, 0, 0])
                    } else {
                        Rgb([255, 255, 255])
                    };
                    for dy in 0..cell_px {
                        for dx in 0..cell_px {
                            img.put_pixel(px0 + dx, py0 + dy, c);
                        }
                    }
                }
                CellRole::ColorPatch(ci) => {
                    let c = Rgb(pal[(ci as usize) % color_count]);
                    for dy in inset..(cell_px - inset) {
                        for dx in inset..(cell_px - inset) {
                            img.put_pixel(px0 + dx, py0 + dy, c);
                        }
                    }
                }
                CellRole::Data => {
                    let st = cell_states[idx] as usize;
                    if st == 0 {
                        // State 0: Empty/Black cell (already [0, 0, 0])
                        continue;
                    }
                    let (lit_idx, shape) = if layout.palette == PaletteMode::Colors8 {
                        if st == 1 {
                            // Blue (#0000FF): Full Square only (drops the 4 hardest dark-blue triangles!)
                            (0usize, 0usize)
                        } else {
                            (1 + (st - 2) / 5, (st - 2) % 5)
                        }
                    } else {
                        ((st - 1) / 5, (st - 1) % 5)
                    };
                    let fg = Rgb(pal[(lit_idx + 1).min(color_count - 1)]);
                    for dy in inset..(cell_px - inset) {
                        let nv = ((dy - inset) as f32 + 0.5) / inner_px;
                        for dx in inset..(cell_px - inset) {
                            let nu = ((dx - inset) as f32 + 0.5) / inner_px;
                            if eval_trisquare_shape(shape, nu, nv) {
                                img.put_pixel(px0 + dx, py0 + dy, fg);
                            }
                        }
                    }
                }
            }
        }
    }

    Ok(img)
}

/// Convert normalized sRGB `[0..1]^3` into CIE L*a*b* (D65).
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

/// Subtract local black background and peak-normalize `rgb / max(R, G, B)` so any uniform
/// camera PSF dimming `alpha * color + (1 - alpha) * bg` on diagonal triangles cancels out 100%!
#[inline]
fn normalize_lit_rgb(rgb: [f32; 3], bg_rgb: [f32; 3]) -> [f32; 3] {
    let r = (rgb[0] - bg_rgb[0]).max(0.0);
    let g = (rgb[1] - bg_rgb[1]).max(0.0);
    let b = (rgb[2] - bg_rgb[2]).max(0.0);
    let peak = r.max(g).max(b).max(0.05);
    [(r / peak).min(1.0), (g / peak).min(1.0), (b / peak).min(1.0)]
}

#[inline]
fn classify_lab_lit(
    raw_lab: [f32; 3],
    norm_lab: [f32; 3],
    raw_refs: &[[f32; 3]],
    norm_refs: &[[f32; 3]],
    is_triangle: bool,
) -> (usize, f32) {
    // Combine peak-normalized CIELAB (immune to triangle PSF dimming & uneven lighting)
    // with a light raw CIELAB term (preserves separation if custom palette has dark+bright same-hue colors).
    let w_norm = if is_triangle { 0.50f32 } else { 0.65f32 };
    let w_raw = 1.0 - w_norm;
    let mut best_idx = 0usize;
    let mut best_d = f32::INFINITY;
    let mut second_d = f32::INFINITY;
    for i in 0..raw_refs.len() {
        let nr = norm_refs[i];
        let nd = ((norm_lab[0] - nr[0]).powi(2)
            + (norm_lab[1] - nr[1]).powi(2)
            + (norm_lab[2] - nr[2]).powi(2))
        .sqrt();
        let rr = raw_refs[i];
        let rd = ((raw_lab[0] - rr[0]).powi(2)
            + (raw_lab[1] - rr[1]).powi(2)
            + (raw_lab[2] - rr[2]).powi(2))
        .sqrt();
        let d = w_norm * nd + w_raw * rd;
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

/// Peak RGB channel intensity `max(R, G, B)` (HSV Value).
/// Unlike Rec.601 luma (where pure Blue is only 0.114 and Red is 0.299), `max(R, G, B)` is
/// ~1.0 for ALL saturated colors (Blue, Red, Indigo, Magenta, Green, Cyan, Yellow, White)
/// and ~0.0 for Black — making dark-vs-lit and triangle quadrant detection uniform across all colors!
#[inline]
fn rgb_luma(c: [f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2])
}

/// Decode a TriSquare frame using a grid-coordinate RGB sampler `sample_grid(gx, gy) -> [f32; 3] in [0..1]`.
/// Uses 4-quadrant interior sampling (`0.28 / 0.72` for shape, `0.30 / 0.70` for triangle color,
/// `0.50` center for full square color) + 1-step EM triangle color self-calibration!
pub fn decode_trisquare_cells<F>(
    layout: &FrameLayout,
    header: &FrameHeader,
    sample_grid: F,
) -> Result<(Vec<u8>, usize, usize, usize)>
where
    F: Fn(f64, f64) -> [f32; 3],
{
    let frame_id: u32 = if header.is_animated {
        header.droplet_id() as u32
    } else {
        0
    };
    let color_count = layout.palette.color_count();
    let tiles_x = layout.mesh_coords_x.len() - 1;
    let tiles_y = layout.mesh_coords_y.len() - 1;

    // 1. Sample global black & white levels from Top-Left finder.
    let mut bg_rgb_acc = [0.0f32; 3];
    for dy in 2..=4 {
        for dx in 2..=4 {
            let c = sample_grid(dx as f64 + 0.5, dy as f64 + 0.5);
            bg_rgb_acc[0] += c[0];
            bg_rgb_acc[1] += c[1];
            bg_rgb_acc[2] += c[2];
        }
    }
    let global_bg_rgb = [bg_rgb_acc[0] / 9.0, bg_rgb_acc[1] / 9.0, bg_rgb_acc[2] / 9.0];
    let global_bg_luma = rgb_luma(global_bg_rgb);

    let mut white_acc = 0.0f32;
    let white_pts = [(1, 1), (2, 1), (3, 1), (4, 1), (5, 1), (1, 5), (5, 5)];
    for &(wx, wy) in &white_pts {
        white_acc += rgb_luma(sample_grid(wx as f64 + 0.5, wy as f64 + 0.5));
    }
    let global_white_luma = white_acc / white_pts.len() as f32;

    // 2. Build per-tile raw + peak-normalized CIELAB reference palettes for lit colors `1..color_count`.
    let mut tile_pals: Vec<Vec<Vec<[f32; 3]>>> = Vec::new();
    let mut tile_pals_norm: Vec<Vec<Vec<[f32; 3]>>> = Vec::new();
    let mut tile_min_lit_luma = vec![vec![(global_bg_luma + 0.25 * (global_white_luma - global_bg_luma)).max(global_bg_luma + 0.08); tiles_x]; tiles_y];

    if color_count > 2 {
        let mut bar_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
        let mut bar_norm_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
        let mut bar_luma_buckets: Vec<Vec<f32>> = vec![Vec::new(); color_count];
        for sw in &layout.ref_bar_swatches {
            let mut rgb_acc = [0.0f32; 3];
            let cnt = (sw.width as usize * sw.height as usize) as f32;
            for dy in 0..sw.height {
                for dx in 0..sw.width {
                    let c = sample_grid(
                        (sw.origin_x + dx) as f64 + 0.5,
                        (sw.origin_y + dy) as f64 + 0.5,
                    );
                    rgb_acc[0] += c[0];
                    rgb_acc[1] += c[1];
                    rgb_acc[2] += c[2];
                }
            }
            let avg = [rgb_acc[0] / cnt, rgb_acc[1] / cnt, rgb_acc[2] / cnt];
            let ci = (sw.color_idx as usize) % color_count;
            bar_buckets[ci].push(rgb_to_lab(avg));
            bar_norm_buckets[ci].push(rgb_to_lab(normalize_lit_rgb(avg, global_bg_rgb)));
            bar_luma_buckets[ci].push(rgb_luma(avg));
        }

        let global_ref: Vec<[f32; 3]> = (0..color_count)
            .map(|c| median_lab(&bar_buckets[c]))
            .collect();
        let global_norm_ref: Vec<[f32; 3]> = (0..color_count)
            .map(|c| median_lab(&bar_norm_buckets[c]))
            .collect();

        let mut global_min_lit = global_white_luma;
        for c in 1..color_count {
            if !bar_luma_buckets[c].is_empty() {
                let mut v = bar_luma_buckets[c].clone();
                v.sort_by(|a, b| a.total_cmp(b));
                let med = v[v.len() / 2];
                if med < global_min_lit {
                    global_min_lit = med;
                }
            }
        }

        let mut patch_samples: Vec<(f64, f64, Vec<[f32; 3]>, Vec<[f32; 3]>, f32)> = Vec::new();
        for patch in &layout.color_patches {
            let mut labs = vec![[0.0f32; 3]; color_count];
            let mut norm_labs = vec![[0.0f32; 3]; color_count];
            let mut min_l = f32::INFINITY;
            let mut patch_min_lit = 1.0f32;
            let mut patch_bg_rgb = global_bg_rgb;
            for dy in 0..patch.patch_h {
                for dx in 0..patch.patch_w {
                    let c_idx = (dy * patch.patch_w + dx) as usize;
                    if c_idx == 0 {
                        patch_bg_rgb = sample_grid(
                            (patch.origin_x + dx) as f64 + 0.5,
                            (patch.origin_y + dy) as f64 + 0.5,
                        );
                    }
                }
            }
            for dy in 0..patch.patch_h {
                for dx in 0..patch.patch_w {
                    let c_idx = (dy * patch.patch_w + dx) as usize;
                    if c_idx < color_count {
                        let c = sample_grid(
                            (patch.origin_x + dx) as f64 + 0.5,
                            (patch.origin_y + dy) as f64 + 0.5,
                        );
                        let lab = rgb_to_lab(c);
                        min_l = min_l.min(lab[0]);
                        if c_idx >= 1 {
                            patch_min_lit = patch_min_lit.min(rgb_luma(c));
                        }
                        labs[c_idx] = lab;
                        norm_labs[c_idx] = rgb_to_lab(normalize_lit_rgb(c, patch_bg_rgb));
                    }
                }
            }
            let mut max_de = 0.0f32;
            for i in 0..color_count {
                for j in (i + 1)..color_count {
                    let de = ((labs[i][0] - labs[j][0]).powi(2)
                        + (labs[i][1] - labs[j][1]).powi(2)
                        + (labs[i][2] - labs[j][2]).powi(2))
                    .sqrt();
                    max_de = max_de.max(de);
                }
            }
            if min_l < 92.0 && max_de > 20.0 {
                patch_samples.push((
                    patch.node_x as f64,
                    patch.node_y as f64,
                    labs,
                    norm_labs,
                    patch_min_lit,
                ));
            }
        }

        tile_pals = vec![vec![global_ref; tiles_x]; tiles_y];
        tile_pals_norm = vec![vec![global_norm_ref; tiles_x]; tiles_y];
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                tile_min_lit_luma[ty][tx] = global_min_lit;
            }
        }
        if !patch_samples.is_empty() {
            for ty in 0..tiles_y {
                let cy = 0.5 * (layout.mesh_coords_y[ty] as f64 + layout.mesh_coords_y[ty + 1] as f64);
                for tx in 0..tiles_x {
                    let cx =
                        0.5 * (layout.mesh_coords_x[tx] as f64 + layout.mesh_coords_x[tx + 1] as f64);
                    let mut by_dist: Vec<(f64, usize)> = patch_samples
                        .iter()
                        .enumerate()
                        .map(|(i, &(px, py, _, _, _))| ((px - cx).hypot(py - cy), i))
                        .collect();
                    by_dist.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let take = by_dist.len().min(5);
                    let mut local_pal = vec![[0.0f32; 3]; color_count];
                    let mut local_norm_pal = vec![[0.0f32; 3]; color_count];
                    for c in 0..color_count {
                        let vals: Vec<[f32; 3]> = by_dist
                            .iter()
                            .take(take)
                            .map(|&(_, i)| patch_samples[i].2[c])
                            .collect();
                        let nvals: Vec<[f32; 3]> = by_dist
                            .iter()
                            .take(take)
                            .map(|&(_, i)| patch_samples[i].3[c])
                            .collect();
                        local_pal[c] = median_lab(&vals);
                        local_norm_pal[c] = median_lab(&nvals);
                    }
                    let mut lit_vals: Vec<f32> = by_dist
                        .iter()
                        .take(take)
                        .map(|&(_, i)| patch_samples[i].4)
                        .collect();
                    lit_vals.sort_by(|a, b| a.total_cmp(b));
                    tile_pals[ty][tx] = local_pal;
                    tile_pals_norm[ty][tx] = local_norm_pal;
                    tile_min_lit_luma[ty][tx] = lit_vals[lit_vals.len() / 2];
                }
            }
        }
    } else {
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                tile_min_lit_luma[ty][tx] = global_white_luma;
            }
        }
    }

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

    // 3. Fast 4-quadrant interior sampling per cell: TL, TR, BL, BR.
    // Offsets (0.28, 0.72) sit cleanly inside each quadrant for shape detection;
    // triangle foreground color uses (0.30, 0.70) and full square uses center (0.50, 0.50).
    const Q_OFFSETS: [(f64, f64); 4] = [(0.28, 0.28), (0.72, 0.28), (0.28, 0.72), (0.72, 0.72)];
    const FG_OFFSETS: [(f64, f64); 4] = [(0.30, 0.30), (0.70, 0.30), (0.30, 0.70), (0.70, 0.70)];

    let num_cells = layout.data_cells.len();
    let mut cell_luma: Vec<[f32; 4]> = Vec::with_capacity(num_cells);
    let mut tile_darks: Vec<Vec<Vec<f32>>> = vec![vec![Vec::new(); tiles_x]; tiles_y];

    for &(x, y) in &layout.data_cells {
        let mut q_luma = [0.0f32; 4];
        let mut cell_min = 1.0f32;
        for q in 0..4 {
            let rgb = sample_grid(x as f64 + Q_OFFSETS[q].0, y as f64 + Q_OFFSETS[q].1);
            let l = rgb_luma(rgb);
            q_luma[q] = l;
            if l < cell_min {
                cell_min = l;
            }
        }
        let tx = tile_index_x(x);
        let ty = tile_index_y(y);
        tile_darks[ty][tx].push(cell_min);
        cell_luma.push(q_luma);
    }

    // Per-tile local black level (12th-percentile darkest quadrant per 24x24 tile).
    let mut tile_bg = vec![vec![global_bg_luma; tiles_x]; tiles_y];
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let vals = &mut tile_darks[ty][tx];
            if vals.len() >= 10 {
                vals.sort_by(|a, b| a.total_cmp(b));
                tile_bg[ty][tx] = vals[(vals.len() as f32 * 0.12) as usize];
            }
        }
    }

    // 4. Pass 1: Classify shape + initial color for every data cell.
    let (states, group_cells, bits_per_group) = trisquare_packing(layout.palette);
    let mut sym_cells = vec![0u8; num_cells];
    let mut conf_cells = vec![1.0f32; num_cells];
    let mut cell_shapes = vec![0u8; num_cells]; // 0=black, 1=square, 2..5=triangles
    let mut cell_shape_confs = vec![1.0f32; num_cells];
    let mut cell_raw_labs = vec![[0.0f32; 3]; num_cells];
    let mut cell_norm_labs = vec![[0.0f32; 3]; num_cells];

    // Collect high-confidence triangle Lab deltas relative to each tile's reference palette
    // for 1-step EM triangle color self-calibration!
    let mut tri_raw_deltas: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
    let mut tri_norm_deltas: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];

    for (phys_i, &(x, y)) in layout.data_cells.iter().enumerate() {
        let tx = tile_index_x(x);
        let ty = tile_index_y(y);
        let bg = tile_bg[ty][tx];
        let min_lit = tile_min_lit_luma[ty][tx];
        let ql = cell_luma[phys_i];

        let mut max_l = ql[0];
        let mut min_l = ql[0];
        let mut dark_q = 0usize;
        for q in 1..4 {
            if ql[q] > max_l {
                max_l = ql[q];
            }
            if ql[q] < min_l {
                min_l = ql[q];
                dark_q = q;
            }
        }

        let dark_thresh = bg + 0.42 * (min_lit - bg).max(0.06);
        if max_l < dark_thresh {
            let margin = ((dark_thresh - max_l) / (min_lit - bg).max(0.08)).clamp(0.0, 1.0);
            sym_cells[phys_i] = 0;
            conf_cells[phys_i] = margin;
            cell_shapes[phys_i] = 0;
            cell_shape_confs[phys_i] = margin;
            continue;
        }

        let span = (max_l - bg).max(0.05);
        let min_ratio = ((min_l - bg) / span).clamp(0.0, 1.0);
        let (shape, fg_rgb, shape_conf) = if min_ratio >= 0.48 {
            let fg = sample_grid(x as f64 + 0.5, y as f64 + 0.5);
            (0usize, fg, ((min_ratio - 0.48) / 0.52).clamp(0.0, 1.0))
        } else {
            let mut second_min = f32::INFINITY;
            for q in 0..4 {
                if q != dark_q && ql[q] < second_min {
                    second_min = ql[q];
                }
            }
            let tri_conf = ((second_min - min_l) / span)
                .min((0.48 - min_ratio) / 0.48)
                .clamp(0.0, 1.0);
            let (sh, opp_q) = match dark_q {
                3 => (1usize, 0usize),
                2 => (2usize, 1usize),
                1 => (3usize, 2usize),
                _ => (4usize, 3usize),
            };
            let fg = sample_grid(x as f64 + FG_OFFSETS[opp_q].0, y as f64 + FG_OFFSETS[opp_q].1);
            (sh, fg, tri_conf)
        };
        cell_shapes[phys_i] = (shape + 1) as u8;
        cell_shape_confs[phys_i] = shape_conf;

        let (state_val, color_conf) = if color_count == 2 {
            (1 + shape, 1.0f32)
        } else {
            let bg_scale = if global_bg_luma > 0.01 {
                (bg / global_bg_luma).clamp(0.5, 1.5)
            } else {
                1.0
            };
            let cell_bg_rgb = [
                (global_bg_rgb[0] * bg_scale).min(bg),
                (global_bg_rgb[1] * bg_scale).min(bg),
                (global_bg_rgb[2] * bg_scale).min(bg),
            ];
            let raw_lab = rgb_to_lab(fg_rgb);
            let norm_lab = rgb_to_lab(normalize_lit_rgb(fg_rgb, cell_bg_rgb));
            cell_raw_labs[phys_i] = raw_lab;
            cell_norm_labs[phys_i] = norm_lab;

            if layout.palette == PaletteMode::Colors8 {
                if shape == 0 {
                    let (lit_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tile_pals[ty][tx][1..],
                        &tile_pals_norm[ty][tx][1..],
                        false,
                    );
                    let st = if lit_idx == 0 {
                        1
                    } else {
                        2 + (lit_idx - 1) * 5
                    };
                    (st, lit_conf)
                } else {
                    let (bright_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tile_pals[ty][tx][2..],
                        &tile_pals_norm[ty][tx][2..],
                        true,
                    );
                    let pal_c = bright_idx + 2;
                    if lit_conf >= 0.25 && shape_conf >= 0.25 {
                        let rref = tile_pals[ty][tx][pal_c];
                        let nref = tile_pals_norm[ty][tx][pal_c];
                        tri_raw_deltas[pal_c].push([
                            raw_lab[0] - rref[0],
                            raw_lab[1] - rref[1],
                            raw_lab[2] - rref[2],
                        ]);
                        tri_norm_deltas[pal_c].push([
                            norm_lab[0] - nref[0],
                            norm_lab[1] - nref[1],
                            norm_lab[2] - nref[2],
                        ]);
                    }
                    (2 + bright_idx * 5 + shape, lit_conf)
                }
            } else {
                let (lit_idx, lit_conf) = classify_lab_lit(
                    raw_lab,
                    norm_lab,
                    &tile_pals[ty][tx][1..],
                    &tile_pals_norm[ty][tx][1..],
                    shape != 0,
                );
                let pal_c = lit_idx + 1;
                if shape != 0 && lit_conf >= 0.25 && shape_conf >= 0.25 {
                    let rref = tile_pals[ty][tx][pal_c];
                    let nref = tile_pals_norm[ty][tx][pal_c];
                    tri_raw_deltas[pal_c].push([
                        raw_lab[0] - rref[0],
                        raw_lab[1] - rref[1],
                        raw_lab[2] - rref[2],
                    ]);
                    tri_norm_deltas[pal_c].push([
                        norm_lab[0] - nref[0],
                        norm_lab[1] - nref[1],
                        norm_lab[2] - nref[2],
                    ]);
                }
                (1 + lit_idx * 5 + shape, lit_conf)
            }
        };

        sym_cells[phys_i] = state_val as u8;
        conf_cells[phys_i] = shape_conf.min(color_conf);
    }

    // 4b. Pass 2 (1-step EM Triangle Color Self-Calibration):
    // Apply damped median square->triangle Lab shift so PSF/ISP triangle desaturation cancels out.
    if color_count > 2 {
        let mut raw_shift = vec![[0.0f32; 3]; color_count];
        let mut norm_shift = vec![[0.0f32; 3]; color_count];
        let mut any_shift = false;
        for c in 1..color_count {
            if tri_raw_deltas[c].len() >= 12 {
                let rm = median_lab(&tri_raw_deltas[c]);
                let nm = median_lab(&tri_norm_deltas[c]);
                raw_shift[c] = [rm[0] * 0.85, rm[1] * 0.85, rm[2] * 0.85];
                norm_shift[c] = [nm[0] * 0.85, nm[1] * 0.85, nm[2] * 0.85];
                any_shift = true;
            }
        }
        if any_shift {
            let mut tri_pals = tile_pals.clone();
            let mut tri_pals_norm = tile_pals_norm.clone();
            for ty in 0..tiles_y {
                for tx in 0..tiles_x {
                    for c in 1..color_count {
                        for ch in 0..3 {
                            tri_pals[ty][tx][c][ch] += raw_shift[c][ch];
                            tri_pals_norm[ty][tx][c][ch] += norm_shift[c][ch];
                        }
                    }
                }
            }
            for (phys_i, &(x, y)) in layout.data_cells.iter().enumerate() {
                let sh_tag = cell_shapes[phys_i];
                if sh_tag < 2 {
                    continue; // Only refine triangles
                }
                let shape = (sh_tag - 1) as usize;
                let tx = tile_index_x(x);
                let ty = tile_index_y(y);
                let raw_lab = cell_raw_labs[phys_i];
                let norm_lab = cell_norm_labs[phys_i];
                let (state_val, color_conf) = if layout.palette == PaletteMode::Colors8 {
                    let (bright_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tri_pals[ty][tx][2..],
                        &tri_pals_norm[ty][tx][2..],
                        true,
                    );
                    (2 + bright_idx * 5 + shape, lit_conf)
                } else {
                    let (lit_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tri_pals[ty][tx][1..],
                        &tri_pals_norm[ty][tx][1..],
                        true,
                    );
                    (1 + lit_idx * 5 + shape, lit_conf)
                };
                sym_cells[phys_i] = state_val as u8;
                conf_cells[phys_i] = cell_shape_confs[phys_i].min(color_conf);
            }
        }
    }

    // 5. Unpack base-`states` groups back into scrambled byte stream.
    let cap_bytes = trisquare_raw_byte_capacity(layout);
    let total_bits = cap_bytes * 8;
    let mut raw_bytes = vec![0u8; cap_bytes];
    let mut byte_conf = vec![1.0f32; cap_bytes];

    let num_groups = num_cells / group_cells;
    let max_valid_val = 1usize << bits_per_group;
    let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);

    for (logical_g, &phys_g) in group_perm.iter().enumerate() {
        let mut val = 0usize;
        let mut min_c = 1.0f32;
        for sym_k in 0..group_cells {
            let p_i = phys_g * group_cells + sym_k;
            let digit = (sym_cells[p_i] as usize).min(states - 1);
            val = val * states + digit;
            min_c = min_c.min(conf_cells[p_i]);
        }
        if val >= max_valid_val {
            min_c = 0.0;
            val &= max_valid_val - 1;
        }
        let bit_base = logical_g * bits_per_group;
        for k in 0..bits_per_group {
            let bp = bit_base + k;
            if bp < total_bits {
                let b_i = bp / 8;
                if ((val >> (bits_per_group - 1 - k)) & 1) != 0 {
                    raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                }
                byte_conf[b_i] = byte_conf[b_i].min(min_c);
            }
        }
    }

    scramble_bytes(&mut raw_bytes, frame_id);

    // 6. Reed-Solomon Errors & Erasures decode (per-block GMD erasure sweep inside decode_interleaved).
    let expected_net_len = if header.is_animated {
        let aligned_sym = (trisquare_animated_symbol_capacity(layout, header.ecc_level) / 8) * 8;
        aligned_sym + 2
    } else {
        header.static_payload_len()
    };

    let stats = decode_interleaved(&raw_bytes, &byte_conf, 0.22, expected_net_len, header.ecc_level)?;

    Ok((
        stats.data,
        stats.total_corrected,
        stats.erasures_used,
        raw_bytes.len(),
    ))
}

#[derive(Debug, Clone, Serialize)]
pub struct TriSquareDiagnostic {
    pub bg_luma: f32,
    pub white_luma: f32,
    pub min_lit_luma: f32,
    pub patches_ok: usize,
    pub patches_total: usize,
    pub min_raw_de: f32,
    pub min_raw_pair: (usize, usize),
    pub min_norm_de: f32,
    pub min_norm_pair: (usize, usize),
    pub measured_palette_rgb: Vec<[u8; 3]>,
    pub pct_black: f32,
    pub pct_square: f32,
    pub pct_triangle: f32,
    pub pct_low_shape_conf: f32,
    pub pct_low_color_conf: f32,
    pub pct_overflow_groups: f32,
    pub rs_blocks_ok: usize,
    pub rs_blocks_total: usize,
    pub rs_corrected: usize,
    pub rs_erasures: usize,
    pub pct_low_byte_conf: f32,
}

/// Run a full non-short-circuiting diagnostic pass over a TriSquare frame to pinpoint
/// whether failures come from calibration, black/shape thresholds, color collision, or RS.
pub fn diagnose_trisquare_cells<F>(
    layout: &FrameLayout,
    header: &FrameHeader,
    sample_grid: F,
) -> TriSquareDiagnostic
where
    F: Fn(f64, f64) -> [f32; 3],
{
    let frame_id: u32 = if header.is_animated {
        header.droplet_id() as u32
    } else {
        0
    };
    let color_count = layout.palette.color_count();
    let tiles_x = layout.mesh_coords_x.len() - 1;
    let tiles_y = layout.mesh_coords_y.len() - 1;

    let mut bg_rgb_acc = [0.0f32; 3];
    for dy in 2..=4 {
        for dx in 2..=4 {
            let c = sample_grid(dx as f64 + 0.5, dy as f64 + 0.5);
            bg_rgb_acc[0] += c[0];
            bg_rgb_acc[1] += c[1];
            bg_rgb_acc[2] += c[2];
        }
    }
    let global_bg_rgb = [bg_rgb_acc[0] / 9.0, bg_rgb_acc[1] / 9.0, bg_rgb_acc[2] / 9.0];
    let global_bg_luma = rgb_luma(global_bg_rgb);

    let mut white_acc = 0.0f32;
    let white_pts = [(1, 1), (2, 1), (3, 1), (4, 1), (5, 1), (1, 5), (5, 5)];
    for &(wx, wy) in &white_pts {
        white_acc += rgb_luma(sample_grid(wx as f64 + 0.5, wy as f64 + 0.5));
    }
    let global_white_luma = white_acc / white_pts.len() as f32;

    let mut tile_pals: Vec<Vec<Vec<[f32; 3]>>> = Vec::new();
    let mut tile_pals_norm: Vec<Vec<Vec<[f32; 3]>>> = Vec::new();
    let mut tile_min_lit_luma =
        vec![vec![(global_bg_luma + 0.25 * (global_white_luma - global_bg_luma)).max(global_bg_luma + 0.08); tiles_x]; tiles_y];
    let mut measured_palette_rgb = vec![[0u8; 3]; color_count];
    let mut patches_ok = 0usize;
    let patches_total = layout.color_patches.len();
    let mut min_raw_de = f32::INFINITY;
    let mut min_raw_pair = (0usize, 0usize);
    let mut min_norm_de = f32::INFINITY;
    let mut min_norm_pair = (0usize, 0usize);
    let mut global_min_lit = global_white_luma;

    if color_count > 2 {
        let mut bar_rgb_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
        let mut bar_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
        let mut bar_norm_buckets: Vec<Vec<[f32; 3]>> = vec![Vec::new(); color_count];
        let mut bar_luma_buckets: Vec<Vec<f32>> = vec![Vec::new(); color_count];
        for sw in &layout.ref_bar_swatches {
            let mut rgb_acc = [0.0f32; 3];
            let cnt = (sw.width as usize * sw.height as usize) as f32;
            for dy in 0..sw.height {
                for dx in 0..sw.width {
                    let c = sample_grid(
                        (sw.origin_x + dx) as f64 + 0.5,
                        (sw.origin_y + dy) as f64 + 0.5,
                    );
                    rgb_acc[0] += c[0];
                    rgb_acc[1] += c[1];
                    rgb_acc[2] += c[2];
                }
            }
            let avg = [rgb_acc[0] / cnt, rgb_acc[1] / cnt, rgb_acc[2] / cnt];
            let ci = (sw.color_idx as usize) % color_count;
            bar_rgb_buckets[ci].push(avg);
            bar_buckets[ci].push(rgb_to_lab(avg));
            bar_norm_buckets[ci].push(rgb_to_lab(normalize_lit_rgb(avg, global_bg_rgb)));
            bar_luma_buckets[ci].push(rgb_luma(avg));
        }
        for c in 0..color_count {
            let med = median_lab(&bar_rgb_buckets[c]);
            measured_palette_rgb[c] = [
                (med[0].clamp(0.0, 1.0) * 255.0).round() as u8,
                (med[1].clamp(0.0, 1.0) * 255.0).round() as u8,
                (med[2].clamp(0.0, 1.0) * 255.0).round() as u8,
            ];
        }
        let global_ref: Vec<[f32; 3]> = (0..color_count).map(|c| median_lab(&bar_buckets[c])).collect();
        let global_norm_ref: Vec<[f32; 3]> =
            (0..color_count).map(|c| median_lab(&bar_norm_buckets[c])).collect();

        for i in 1..color_count {
            for j in (i + 1)..color_count {
                let rd = ((global_ref[i][0] - global_ref[j][0]).powi(2)
                    + (global_ref[i][1] - global_ref[j][1]).powi(2)
                    + (global_ref[i][2] - global_ref[j][2]).powi(2))
                .sqrt();
                if rd < min_raw_de {
                    min_raw_de = rd;
                    min_raw_pair = (i, j);
                }
                let nd = ((global_norm_ref[i][0] - global_norm_ref[j][0]).powi(2)
                    + (global_norm_ref[i][1] - global_norm_ref[j][1]).powi(2)
                    + (global_norm_ref[i][2] - global_norm_ref[j][2]).powi(2))
                .sqrt();
                if nd < min_norm_de {
                    min_norm_de = nd;
                    min_norm_pair = (i, j);
                }
            }
        }

        for c in 1..color_count {
            if !bar_luma_buckets[c].is_empty() {
                let mut v = bar_luma_buckets[c].clone();
                v.sort_by(|a, b| a.total_cmp(b));
                let med = v[v.len() / 2];
                if med < global_min_lit {
                    global_min_lit = med;
                }
            }
        }

        let mut patch_samples: Vec<(f64, f64, Vec<[f32; 3]>, Vec<[f32; 3]>, f32)> = Vec::new();
        for patch in &layout.color_patches {
            let mut labs = vec![[0.0f32; 3]; color_count];
            let mut norm_labs = vec![[0.0f32; 3]; color_count];
            let mut min_l = f32::INFINITY;
            let mut patch_min_lit = 1.0f32;
            let mut patch_bg_rgb = global_bg_rgb;
            for dy in 0..patch.patch_h {
                for dx in 0..patch.patch_w {
                    if (dy * patch.patch_w + dx) == 0 {
                        patch_bg_rgb = sample_grid(
                            (patch.origin_x + dx) as f64 + 0.5,
                            (patch.origin_y + dy) as f64 + 0.5,
                        );
                    }
                }
            }
            for dy in 0..patch.patch_h {
                for dx in 0..patch.patch_w {
                    let c_idx = (dy * patch.patch_w + dx) as usize;
                    if c_idx < color_count {
                        let c = sample_grid(
                            (patch.origin_x + dx) as f64 + 0.5,
                            (patch.origin_y + dy) as f64 + 0.5,
                        );
                        let lab = rgb_to_lab(c);
                        min_l = min_l.min(lab[0]);
                        if c_idx >= 1 {
                            patch_min_lit = patch_min_lit.min(rgb_luma(c));
                        }
                        labs[c_idx] = lab;
                        norm_labs[c_idx] = rgb_to_lab(normalize_lit_rgb(c, patch_bg_rgb));
                    }
                }
            }
            let mut max_de = 0.0f32;
            for i in 0..color_count {
                for j in (i + 1)..color_count {
                    let de = ((labs[i][0] - labs[j][0]).powi(2)
                        + (labs[i][1] - labs[j][1]).powi(2)
                        + (labs[i][2] - labs[j][2]).powi(2))
                    .sqrt();
                    max_de = max_de.max(de);
                }
            }
            if min_l < 92.0 && max_de > 20.0 {
                patch_samples.push((
                    patch.node_x as f64,
                    patch.node_y as f64,
                    labs,
                    norm_labs,
                    patch_min_lit,
                ));
            }
        }
        patches_ok = patch_samples.len();

        tile_pals = vec![vec![global_ref; tiles_x]; tiles_y];
        tile_pals_norm = vec![vec![global_norm_ref; tiles_x]; tiles_y];
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                tile_min_lit_luma[ty][tx] = global_min_lit;
            }
        }
        if !patch_samples.is_empty() {
            for ty in 0..tiles_y {
                let cy = 0.5 * (layout.mesh_coords_y[ty] as f64 + layout.mesh_coords_y[ty + 1] as f64);
                for tx in 0..tiles_x {
                    let cx =
                        0.5 * (layout.mesh_coords_x[tx] as f64 + layout.mesh_coords_x[tx + 1] as f64);
                    let mut by_dist: Vec<(f64, usize)> = patch_samples
                        .iter()
                        .enumerate()
                        .map(|(i, &(px, py, _, _, _))| ((px - cx).hypot(py - cy), i))
                        .collect();
                    by_dist.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let take = by_dist.len().min(5);
                    let mut local_pal = vec![[0.0f32; 3]; color_count];
                    let mut local_norm_pal = vec![[0.0f32; 3]; color_count];
                    for c in 0..color_count {
                        let vals: Vec<[f32; 3]> = by_dist
                            .iter()
                            .take(take)
                            .map(|&(_, i)| patch_samples[i].2[c])
                            .collect();
                        let nvals: Vec<[f32; 3]> = by_dist
                            .iter()
                            .take(take)
                            .map(|&(_, i)| patch_samples[i].3[c])
                            .collect();
                        local_pal[c] = median_lab(&vals);
                        local_norm_pal[c] = median_lab(&nvals);
                    }
                    let mut lit_vals: Vec<f32> = by_dist
                        .iter()
                        .take(take)
                        .map(|&(_, i)| patch_samples[i].4)
                        .collect();
                    lit_vals.sort_by(|a, b| a.total_cmp(b));
                    tile_pals[ty][tx] = local_pal;
                    tile_pals_norm[ty][tx] = local_norm_pal;
                    tile_min_lit_luma[ty][tx] = lit_vals[lit_vals.len() / 2];
                }
            }
        }
    } else {
        min_raw_de = 100.0;
        min_norm_de = 100.0;
        for ty in 0..tiles_y {
            for tx in 0..tiles_x {
                tile_min_lit_luma[ty][tx] = global_white_luma;
            }
        }
    }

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

    const Q_OFFSETS: [(f64, f64); 4] = [(0.28, 0.28), (0.72, 0.28), (0.28, 0.72), (0.72, 0.72)];
    let num_cells = layout.data_cells.len();
    let mut cell_q_rgb: Vec<[[f32; 3]; 4]> = Vec::with_capacity(num_cells);
    let mut cell_q_luma: Vec<[f32; 4]> = Vec::with_capacity(num_cells);
    let mut tile_darks: Vec<Vec<Vec<f32>>> = vec![vec![Vec::new(); tiles_x]; tiles_y];

    for &(x, y) in &layout.data_cells {
        let mut q_rgb = [[0.0f32; 3]; 4];
        let mut q_luma = [0.0f32; 4];
        let mut cell_min = 1.0f32;
        for q in 0..4 {
            let rgb = sample_grid(x as f64 + Q_OFFSETS[q].0, y as f64 + Q_OFFSETS[q].1);
            let l = rgb_luma(rgb);
            q_rgb[q] = rgb;
            q_luma[q] = l;
            if l < cell_min {
                cell_min = l;
            }
        }
        let tx = tile_index_x(x);
        let ty = tile_index_y(y);
        tile_darks[ty][tx].push(cell_min);
        cell_q_rgb.push(q_rgb);
        cell_q_luma.push(q_luma);
    }

    let mut tile_bg = vec![vec![global_bg_luma; tiles_x]; tiles_y];
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let vals = &mut tile_darks[ty][tx];
            if vals.len() >= 10 {
                vals.sort_by(|a, b| a.total_cmp(b));
                tile_bg[ty][tx] = vals[(vals.len() as f32 * 0.12) as usize];
            }
        }
    }

    let (states, group_cells, bits_per_group) = trisquare_packing(layout.palette);
    let mut sym_cells = vec![0u8; num_cells];
    let mut conf_cells = vec![1.0f32; num_cells];

    let mut cnt_black = 0usize;
    let mut cnt_square = 0usize;
    let mut cnt_tri = 0usize;
    let mut cnt_low_shape = 0usize;
    let mut cnt_low_color = 0usize;

    for (phys_i, &(x, y)) in layout.data_cells.iter().enumerate() {
        let tx = tile_index_x(x);
        let ty = tile_index_y(y);
        let bg = tile_bg[ty][tx];
        let min_lit = tile_min_lit_luma[ty][tx];
        let ql = cell_q_luma[phys_i];
        let qrgb = cell_q_rgb[phys_i];

        let mut max_l = ql[0];
        let mut min_l = ql[0];
        let mut dark_q = 0usize;
        for q in 1..4 {
            if ql[q] > max_l {
                max_l = ql[q];
            }
            if ql[q] < min_l {
                min_l = ql[q];
                dark_q = q;
            }
        }

        let dark_thresh = bg + 0.42 * (min_lit - bg).max(0.06);
        if max_l < dark_thresh {
            let margin = ((dark_thresh - max_l) / (min_lit - bg).max(0.08)).clamp(0.0, 1.0);
            sym_cells[phys_i] = 0;
            conf_cells[phys_i] = margin;
            cnt_black += 1;
            if margin < 0.20 {
                cnt_low_shape += 1;
            }
            continue;
        }

        let span = (max_l - bg).max(0.05);
        let min_ratio = ((min_l - bg) / span).clamp(0.0, 1.0);

        let (shape, fg_rgb, shape_conf) = if min_ratio >= 0.48 {
            cnt_square += 1;
            let avg = [
                0.25 * (qrgb[0][0] + qrgb[1][0] + qrgb[2][0] + qrgb[3][0]),
                0.25 * (qrgb[0][1] + qrgb[1][1] + qrgb[2][1] + qrgb[3][1]),
                0.25 * (qrgb[0][2] + qrgb[1][2] + qrgb[2][2] + qrgb[3][2]),
            ];
            (0usize, avg, ((min_ratio - 0.48) / 0.52).clamp(0.0, 1.0))
        } else {
            cnt_tri += 1;
            let mut second_min = f32::INFINITY;
            for q in 0..4 {
                if q != dark_q && ql[q] < second_min {
                    second_min = ql[q];
                }
            }
            let tri_conf = ((second_min - min_l) / span)
                .min((0.48 - min_ratio) / 0.48)
                .clamp(0.0, 1.0);
            let (sh, opp_q) = match dark_q {
                3 => (1usize, 0usize),
                2 => (2usize, 1usize),
                1 => (3usize, 2usize),
                _ => (4usize, 3usize),
            };
            (sh, qrgb[opp_q], tri_conf)
        };
        if shape_conf < 0.20 {
            cnt_low_shape += 1;
        }

        let (state_val, color_conf) = if color_count == 2 {
            (1 + shape, 1.0f32)
        } else {
            let bg_scale = if global_bg_luma > 0.01 {
                (bg / global_bg_luma).clamp(0.5, 1.5)
            } else {
                1.0
            };
            let cell_bg_rgb = [
                (global_bg_rgb[0] * bg_scale).min(bg),
                (global_bg_rgb[1] * bg_scale).min(bg),
                (global_bg_rgb[2] * bg_scale).min(bg),
            ];
            let raw_lab = rgb_to_lab(fg_rgb);
            let norm_lab = rgb_to_lab(normalize_lit_rgb(fg_rgb, cell_bg_rgb));
            if layout.palette == PaletteMode::Colors8 {
                if shape == 0 {
                    let (lit_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tile_pals[ty][tx][1..],
                        &tile_pals_norm[ty][tx][1..],
                        false,
                    );
                    let st = if lit_idx == 0 { 1 } else { 2 + (lit_idx - 1) * 5 };
                    (st, lit_conf)
                } else {
                    let (bright_idx, lit_conf) = classify_lab_lit(
                        raw_lab,
                        norm_lab,
                        &tile_pals[ty][tx][2..],
                        &tile_pals_norm[ty][tx][2..],
                        true,
                    );
                    (2 + bright_idx * 5 + shape, lit_conf)
                }
            } else {
                let (lit_idx, lit_conf) = classify_lab_lit(
                    raw_lab,
                    norm_lab,
                    &tile_pals[ty][tx][1..],
                    &tile_pals_norm[ty][tx][1..],
                    shape != 0,
                );
                (1 + lit_idx * 5 + shape, lit_conf)
            }
        };
        if color_conf < 0.20 {
            cnt_low_color += 1;
        }
        sym_cells[phys_i] = state_val as u8;
        conf_cells[phys_i] = shape_conf.min(color_conf);
    }

    let cap_bytes = trisquare_raw_byte_capacity(layout);
    let total_bits = cap_bytes * 8;
    let mut raw_bytes = vec![0u8; cap_bytes];
    let mut byte_conf = vec![1.0f32; cap_bytes];

    let num_groups = num_cells / group_cells;
    let max_valid_val = 1usize << bits_per_group;
    let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
    let mut overflow_groups = 0usize;

    for (logical_g, &phys_g) in group_perm.iter().enumerate() {
        let mut val = 0usize;
        let mut min_c = 1.0f32;
        for sym_k in 0..group_cells {
            let p_i = phys_g * group_cells + sym_k;
            let digit = (sym_cells[p_i] as usize).min(states - 1);
            val = val * states + digit;
            min_c = min_c.min(conf_cells[p_i]);
        }
        if val >= max_valid_val {
            overflow_groups += 1;
            min_c = 0.0;
            val &= max_valid_val - 1;
        }
        let bit_base = logical_g * bits_per_group;
        for k in 0..bits_per_group {
            let bp = bit_base + k;
            if bp < total_bits {
                let b_i = bp / 8;
                if ((val >> (bits_per_group - 1 - k)) & 1) != 0 {
                    raw_bytes[b_i] |= 1 << (7 - (bp % 8));
                }
                byte_conf[b_i] = byte_conf[b_i].min(min_c);
            }
        }
    }

    scramble_bytes(&mut raw_bytes, frame_id);
    let expected_net_len = if header.is_animated {
        let aligned_sym = (trisquare_animated_symbol_capacity(layout, header.ecc_level) / 8) * 8;
        aligned_sym + 2
    } else {
        header.static_payload_len()
    };

    let (rs_blocks_ok, rs_blocks_total, rs_corrected, rs_erasures, pct_low_byte_conf) =
        diagnose_interleaved_blocks(&raw_bytes, &byte_conf, 0.22, expected_net_len, header.ecc_level);

    let nc = num_cells.max(1) as f32;
    let ng = num_groups.max(1) as f32;
    TriSquareDiagnostic {
        bg_luma: global_bg_luma,
        white_luma: global_white_luma,
        min_lit_luma: global_min_lit,
        patches_ok,
        patches_total,
        min_raw_de: if min_raw_de.is_finite() { min_raw_de } else { 0.0 },
        min_raw_pair,
        min_norm_de: if min_norm_de.is_finite() { min_norm_de } else { 0.0 },
        min_norm_pair,
        measured_palette_rgb,
        pct_black: cnt_black as f32 * 100.0 / nc,
        pct_square: cnt_square as f32 * 100.0 / nc,
        pct_triangle: cnt_tri as f32 * 100.0 / nc,
        pct_low_shape_conf: cnt_low_shape as f32 * 100.0 / nc,
        pct_low_color_conf: cnt_low_color as f32 * 100.0 / nc,
        pct_overflow_groups: overflow_groups as f32 * 100.0 / ng,
        rs_blocks_ok,
        rs_blocks_total,
        rs_corrected,
        rs_erasures,
        pct_low_byte_conf,
    }
}
