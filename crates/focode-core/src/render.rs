use crate::config::PaletteMode;
use crate::ecc::{scramble_bytes, spatial_permutation};
use crate::error::{FocodeError, Result};
use crate::layout::{palette_rgb, CellRole, FrameHeader, FrameLayout, QUIET_ZONE};
use image::codecs::gif::{GifEncoder, Repeat};
use image::codecs::png::PngEncoder;
use image::{Delay, Frame, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage};
use std::io::Cursor;

/// Render a single encoded frame (already RS-encoded and block-interleaved) into an `RgbImage`.
pub fn render_frame(
    layout: &FrameLayout,
    header: &FrameHeader,
    rs_interleaved_bytes: &[u8],
    frame_id: u32,
    cell_px: u32,
) -> Result<RgbImage> {
    render_frame_with_palette(layout, header, rs_interleaved_bytes, frame_id, cell_px, None)
}

/// Render a single encoded frame with an optional user-selected RGB palette override.
/// When `custom_palette` is `Some` and has at least `layout.palette.color_count()` entries,
/// both data cells and dynamic calibration swatches (Bottom Reference Bar + local patches)
/// use those custom RGB colors automatically.
pub fn render_frame_with_palette(
    layout: &FrameLayout,
    header: &FrameHeader,
    rs_interleaved_bytes: &[u8],
    frame_id: u32,
    cell_px: u32,
    custom_palette: Option<&[[u8; 3]]>,
) -> Result<RgbImage> {
    render_frame_internal(
        layout,
        header,
        rs_interleaved_bytes,
        frame_id,
        cell_px,
        custom_palette,
        false,
    )
}

/// Render a Spatial Grid frame in **Dark Anti-Bloom Mode**:
/// - Pure black `#000000` background & compact 2-cell quiet zone
/// - 1-cell white halo around each 7x7 corner finder for reliable dark-mode detection
/// - 1-px black anti-bloom isolation gap around every colored data cell & calibration swatch
///   so bright OLED/LCD colors never bleed into neighboring cells.
pub fn render_frame_dark_anti_bloom(
    layout: &FrameLayout,
    header: &FrameHeader,
    rs_interleaved_bytes: &[u8],
    frame_id: u32,
    cell_px: u32,
    custom_palette: Option<&[[u8; 3]]>,
) -> Result<RgbImage> {
    render_frame_internal(
        layout,
        header,
        rs_interleaved_bytes,
        frame_id,
        cell_px.max(6),
        custom_palette,
        true,
    )
}

fn render_frame_internal(
    layout: &FrameLayout,
    header: &FrameHeader,
    rs_interleaved_bytes: &[u8],
    frame_id: u32,
    cell_px: u32,
    custom_palette: Option<&[[u8; 3]]>,
    dark_anti_bloom: bool,
) -> Result<RgbImage> {
    let cap = layout.raw_byte_capacity();
    if rs_interleaved_bytes.len() > cap {
        return Err(FocodeError::Layout(format!(
            "encoded bytes {} exceed frame raw capacity {}",
            rs_interleaved_bytes.len(),
            cap
        )));
    }

    let cell_px = cell_px.max(1);
    let w = layout.grid_w as usize;
    let h = layout.grid_h as usize;
    let header_cw = header.encode_rs()?;

    // Prepare scrambled byte buffer of exact frame capacity.
    let mut buf = vec![0u8; cap];
    buf[..rs_interleaved_bytes.len()].copy_from_slice(rs_interleaved_bytes);
    scramble_bytes(&mut buf, frame_id);

    // Build cell color grid (grid_w x grid_h).
    let default_pal = palette_rgb(layout.palette);
    let color_count = layout.palette.color_count();
    let pal: &[[u8; 3]] = match custom_palette {
        Some(cp) if cp.len() >= color_count => &cp[..color_count],
        _ => default_pal,
    };
    let mut cell_colors = vec![[255u8, 255u8, 255u8]; w * h];
    for (idx, &role) in layout.roles.iter().enumerate() {
        cell_colors[idx] = match role {
            CellRole::FinderBlack | CellRole::AlignmentBlack => [0, 0, 0],
            CellRole::FinderWhite | CellRole::AlignmentWhite => [255, 255, 255],
            CellRole::ColorPatch(c) => pal[(c as usize) % pal.len()],
            CellRole::Header(bit_idx) => {
                let b = (header_cw[(bit_idx / 8) as usize] >> (7 - (bit_idx % 8))) & 1;
                if b == 0 { [0, 0, 0] } else { [255, 255, 255] }
            }
            CellRole::Data => [255, 255, 255],
        };
    }

    // 2D spatial permutation + palette modulation (2, 3, 4, 6, or 8 colors).
    let num_cells = layout.data_cells.len();
    let total_bits = buf.len() * 8;

    let get_bit = |bit_pos: usize| -> u8 {
        if bit_pos < total_bits {
            (buf[bit_pos / 8] >> (7 - (bit_pos % 8))) & 1
        } else {
            0
        }
    };

    match layout.palette {
        PaletteMode::Colors2 => {
            let num_byte_slots = num_cells / 8;
            let byte_perm = spatial_permutation(num_byte_slots, layout.grid_size, frame_id);
            for (logical_b, &phys_b) in byte_perm.iter().enumerate() {
                let byte_val = buf.get(logical_b).copied().unwrap_or(0);
                for bit_k in 0..8usize {
                    let b0 = ((byte_val >> (7 - bit_k)) & 1) as usize;
                    let (x, y) = layout.data_cells[phys_b * 8 + bit_k];
                    cell_colors[y as usize * w + x as usize] = pal[b0];
                }
            }
        }
        PaletteMode::Colors3 => {
            // 2 cells of base-3 carry 3 bits (3^2 = 9 >= 8, state 8 is reserved/invalid -> RS erasure).
            let num_groups = num_cells / 2;
            let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
            for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                let bit_base = logical_g * 3;
                let val3 = ((get_bit(bit_base) as usize) << 2)
                    | ((get_bit(bit_base + 1) as usize) << 1)
                    | (get_bit(bit_base + 2) as usize);
                let d0 = val3 / 3;
                let d1 = val3 % 3;
                let (x0, y0) = layout.data_cells[phys_g * 2];
                let (x1, y1) = layout.data_cells[phys_g * 2 + 1];
                cell_colors[y0 as usize * w + x0 as usize] = pal[d0];
                cell_colors[y1 as usize * w + x1 as usize] = pal[d1];
            }
        }
        PaletteMode::Colors4 => {
            let num_byte_slots = num_cells / 4;
            let byte_perm = spatial_permutation(num_byte_slots, layout.grid_size, frame_id);
            for (logical_b, &phys_b) in byte_perm.iter().enumerate() {
                let byte_val = buf.get(logical_b).copied().unwrap_or(0);
                for sym_k in 0..4usize {
                    let c_idx = ((byte_val >> (6 - sym_k * 2)) & 0x03) as usize;
                    let (x, y) = layout.data_cells[phys_b * 4 + sym_k];
                    cell_colors[y as usize * w + x as usize] = pal[c_idx];
                }
            }
        }
        PaletteMode::Colors5 => {
            // 4 cells of base-5 hold 5^4 = 625 >= 512 = 2^9 -> 9 bits per 4 cells (2.25 bits/cell).
            let num_groups = num_cells / 4;
            let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
            for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                let bit_base = logical_g * 9;
                let mut val9 = 0usize;
                for k in 0..9 {
                    val9 = (val9 << 1) | (get_bit(bit_base + k) as usize);
                }
                let mut tmp = val9;
                let mut digits = [0usize; 4];
                for d in (0..4).rev() {
                    digits[d] = tmp % 5;
                    tmp /= 5;
                }
                for sym_k in 0..4usize {
                    let (x, y) = layout.data_cells[phys_g * 4 + sym_k];
                    cell_colors[y as usize * w + x as usize] = pal[digits[sym_k]];
                }
            }
        }
        PaletteMode::Colors6 => {
            let num_groups = num_cells / 4;
            let group_perm = spatial_permutation(num_groups, layout.grid_size, frame_id);
            for (logical_g, &phys_g) in group_perm.iter().enumerate() {
                let bit_base = logical_g * 10;
                let mut val10 = 0usize;
                for k in 0..10 {
                    val10 = (val10 << 1) | (get_bit(bit_base + k) as usize);
                }
                let mut tmp = val10;
                let mut digits = [0usize; 4];
                for d in (0..4).rev() {
                    digits[d] = tmp % 6;
                    tmp /= 6;
                }
                for sym_k in 0..4usize {
                    let (x, y) = layout.data_cells[phys_g * 4 + sym_k];
                    cell_colors[y as usize * w + x as usize] = pal[digits[sym_k]];
                }
            }
        }
        PaletteMode::Colors8 => {
            let perm = spatial_permutation(num_cells, layout.grid_size, frame_id);
            for (logical_i, &phys_idx) in perm.iter().enumerate() {
                let bit_base = logical_i * 3;
                let b0 = get_bit(bit_base);
                let b1 = get_bit(bit_base + 1);
                let b2 = get_bit(bit_base + 2);
                let color_idx = ((b0 << 2) | (b1 << 1) | b2) as usize;
                let (x, y) = layout.data_cells[phys_idx];
                cell_colors[y as usize * w + x as usize] = pal[color_idx];
            }
        }
    }

    // Rasterize with Quiet Zone on all four sides (compact 2-cell dark quiet zone in Dark Anti-Bloom mode).
    let qz = if dark_anti_bloom { 2u32 } else { QUIET_ZONE };
    let bg_color = if dark_anti_bloom {
        Rgb([0, 0, 0])
    } else {
        Rgb([255, 255, 255])
    };
    let img_w = (layout.grid_w as u32 + 2 * qz) * cell_px;
    let img_h = (layout.grid_h as u32 + 2 * qz) * cell_px;
    let mut img = RgbImage::from_pixel(img_w, img_h, bg_color);

    if dark_anti_bloom {
        // 1-cell white separator halo around each 7x7 corner finder so 1:1:3:1:1 detection is rock-solid on black.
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
    }

    for y in 0..layout.grid_h as u32 {
        let py0 = (y + qz) * cell_px;
        for x in 0..layout.grid_w as u32 {
            let idx = y as usize * w + x as usize;
            let color = Rgb(cell_colors[idx]);
            let px0 = (x + qz) * cell_px;
            let role = layout.roles[idx];
            // In Dark Anti-Bloom mode, draw a 1px pure-black isolation gap around Data and ColorPatch cells
            // (matching fill factor on both so camera PSF affects calibration swatches & data equally).
            let inset = if dark_anti_bloom
                && cell_px >= 6
                && matches!(role, CellRole::Data | CellRole::ColorPatch(_))
            {
                1u32
            } else {
                0u32
            };
            for dy in inset..(cell_px - inset) {
                for dx in inset..(cell_px - inset) {
                    img.put_pixel(px0 + dx, py0 + dy, color);
                }
            }
        }
    }

    Ok(img)
}

/// Encode an `RgbImage` to PNG bytes.
pub fn encode_png(img: &RgbImage) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    encoder
        .write_image(
            img.as_raw(),
            img.width(),
            img.height(),
            image::ExtendedColorType::Rgb8,
        )
        .map_err(|e| FocodeError::Io(format!("PNG encode failed: {e}")))?;
    Ok(out)
}

/// Convert an `RgbImage` to an RGBA byte vector (for HTML5 Canvas `ImageData` in WASM).
pub fn rgb_to_rgba_bytes(img: &RgbImage) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((img.width() * img.height() * 4) as usize);
    for p in img.pixels() {
        rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
    }
    rgba
}

/// Encode a sequence of `RgbImage` frames into an animated GIF at `fps`.
pub fn encode_gif(frames: &[RgbImage], fps: u8) -> Result<Vec<u8>> {
    if frames.is_empty() {
        return Err(FocodeError::Io("cannot encode GIF from 0 frames".into()));
    }
    let delay_ms = (1000u32 / (fps.max(1) as u32)).max(20);
    let mut buf = Cursor::new(Vec::new());
    {
        let mut encoder = GifEncoder::new_with_speed(&mut buf, 10);
        encoder
            .set_repeat(Repeat::Infinite)
            .map_err(|e| FocodeError::Io(format!("GIF repeat error: {e}")))?;
        for img in frames {
            let rgba = RgbaImage::from_fn(img.width(), img.height(), |x, y| {
                let p = img.get_pixel(x, y);
                Rgba([p[0], p[1], p[2], 255])
            });
            let frame = Frame::from_parts(
                rgba,
                0,
                0,
                Delay::from_numer_denom_ms(delay_ms, 1),
            );
            encoder
                .encode_frame(frame)
                .map_err(|e| FocodeError::Io(format!("GIF frame encode failed: {e}")))?;
        }
    }
    Ok(buf.into_inner())
}
