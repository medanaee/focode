use crate::compression::compress_adaptive;
use crate::config::{
    AspectRatio, EccLevel, EncodeConfig, ModulationKind, OperatingMode, PaletteMode, PayloadKind,
    PhysicalProfile,
};
use crate::ecc::{crc16_ccitt, encode_interleaved};
use crate::error::{FocodeError, Result};
use crate::fountain::FountainEncoder;
use crate::layout::{select_static_grid_with_options, FrameHeader, FrameLayout, MAGIC_VERSION};
use crate::packing::pack;
use crate::render::{render_frame_dark_anti_bloom, render_frame_with_palette};
use crate::trisquare::{
    render_trisquare_frame, select_trisquare_static_grid, trisquare_animated_symbol_capacity,
    trisquare_net_payload_capacity,
};
use image::RgbImage;
use serde::{Deserialize, Serialize};

/// Metadata summarizing an encoded static image.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaticEncodeResult {
    #[serde(skip)]
    pub image: RgbImage,
    pub mode: OperatingMode,
    pub grid_size: u16,
    pub raw_input_bytes: usize,
    pub packed_bytes: usize,
    pub compressed_bytes: usize,
    pub compressed: bool,
    pub ecc_level: EccLevel,
    pub max_static_bytes: usize,
}

/// Capacity check summary returned before encoding (useful for UI capacity meters).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapacityEstimate {
    pub mode: OperatingMode,
    pub profile: PhysicalProfile,
    pub ecc_level: EccLevel,
    pub raw_input_bytes: usize,
    pub compressed_bytes: usize,
    pub max_static_bytes: Option<usize>,
    pub fits_static: bool,
    pub suggested_mode: Option<OperatingMode>,
    pub estimated_grid_size: u16,
    pub estimated_source_blocks_k: usize,
    pub estimated_scan_seconds: f32,
}

/// Select an adaptive grid size for animated streams:
/// if the entire framed payload fits into a single source block (`K = 1`) at a smaller
/// grid (48, 56, 64, 72, 80, 88, 96), pick the smallest such multiple-of-4 grid for
/// larger, faster-to-scan cells; otherwise use the configured animated target grid (96..=120).
fn select_adaptive_trisquare_animated_grid(
    net_bytes: usize,
    palette: PaletteMode,
    aspect: AspectRatio,
    ecc: EccLevel,
    target_grid: u16,
) -> FrameLayout {
    let framed_len = net_bytes + 4;
    for &n in &[48u16, 56, 64, 72, 80, 88, 96] {
        if n >= target_grid {
            break;
        }
        let cand = FrameLayout::build_with_options(n, palette, aspect);
        let sym_cap = (trisquare_animated_symbol_capacity(&cand, ecc) / 8) * 8;
        if sym_cap >= framed_len && sym_cap >= 16 {
            return cand;
        }
    }
    FrameLayout::build_with_options(target_grid, palette, aspect)
}

fn select_adaptive_animated_grid(
    net_bytes: usize,
    palette: PaletteMode,
    aspect: AspectRatio,
    ecc: EccLevel,
    target_grid: u16,
) -> FrameLayout {
    let framed_len = net_bytes + 4;
    for &n in &[48u16, 56, 64, 72, 80, 88, 96] {
        if n >= target_grid {
            break;
        }
        let candidate = FrameLayout::build_with_options(n, palette, aspect);
        let sym_cap = (candidate.animated_symbol_capacity(ecc) / 8) * 8;
        if sym_cap >= framed_len && sym_cap >= 16 {
            return candidate;
        }
    }
    FrameLayout::build_with_options(target_grid, palette, aspect)
}

/// Estimate capacity, compression size, and upgrade recommendation for a given payload and config.
pub fn estimate_capacity(payload: &[u8], config: &EncodeConfig) -> Result<CapacityEstimate> {
    let packed = pack(payload, config.payload_kind)?;
    let comp = compress_adaptive(
        &packed,
        config.compression_level,
        config.dictionary.as_deref(),
    )?;
    let net_bytes = comp.data_with_checksum.len();
    let ecc = config.effective_ecc();
    let palette = config.effective_palette();

    if config.modulation == ModulationKind::TriSquare {
        if config.animation {
            let layout = select_adaptive_trisquare_animated_grid(
                net_bytes,
                palette,
                config.aspect,
                ecc,
                config.effective_animated_grid(),
            );
            let sym_size = (trisquare_animated_symbol_capacity(&layout, ecc) / 8) * 8;
            let k = (net_bytes + 4).div_ceil(sym_size).max(1);
            let fps = config.fps.max(1) as f32;
            return Ok(CapacityEstimate {
                mode: config.mode(),
                profile: config.profile,
                ecc_level: ecc,
                raw_input_bytes: payload.len(),
                compressed_bytes: net_bytes,
                max_static_bytes: None,
                fits_static: true,
                suggested_mode: None,
                estimated_grid_size: layout.grid_size,
                estimated_source_blocks_k: k,
                estimated_scan_seconds: (k as f32 * 1.15) / fps,
            });
        } else {
            let max_n = config.profile.max_static_grid_size();
            let max_layout = FrameLayout::build_with_options(max_n, palette, config.aspect);
            let max_bytes = trisquare_net_payload_capacity(&max_layout, ecc);
            return match select_trisquare_static_grid(net_bytes, palette, config.aspect, ecc, max_n) {
                Some(layout) => Ok(CapacityEstimate {
                    mode: config.mode(),
                    profile: config.profile,
                    ecc_level: ecc,
                    raw_input_bytes: payload.len(),
                    compressed_bytes: net_bytes,
                    max_static_bytes: Some(max_bytes),
                    fits_static: true,
                    suggested_mode: None,
                    estimated_grid_size: layout.grid_size,
                    estimated_source_blocks_k: 1,
                    estimated_scan_seconds: 0.25,
                }),
                None => Ok(CapacityEstimate {
                    mode: config.mode(),
                    profile: config.profile,
                    ecc_level: ecc,
                    raw_input_bytes: payload.len(),
                    compressed_bytes: net_bytes,
                    max_static_bytes: Some(max_bytes),
                    fits_static: false,
                    suggested_mode: Some(OperatingMode::ColorAnimated),
                    estimated_grid_size: max_n,
                    estimated_source_blocks_k: 1,
                    estimated_scan_seconds: 0.0,
                }),
            };
        }
    }

    if config.animation {
        let layout = select_adaptive_animated_grid(
            net_bytes,
            palette,
            config.aspect,
            ecc,
            config.effective_animated_grid(),
        );
        let grid = layout.grid_size;
        let sym_size = (layout.animated_symbol_capacity(ecc) / 8) * 8;
        let k = (net_bytes + 4).div_ceil(sym_size).max(1);
        let fps = config.fps.max(1) as f32;
        let scan_secs = (k as f32 * 1.15) / fps;
        Ok(CapacityEstimate {
            mode: config.mode(),
            profile: config.profile,
            ecc_level: ecc,
            raw_input_bytes: payload.len(),
            compressed_bytes: net_bytes,
            max_static_bytes: None,
            fits_static: true,
            suggested_mode: None,
            estimated_grid_size: grid,
            estimated_source_blocks_k: k,
            estimated_scan_seconds: scan_secs,
        })
    } else {
        let max_layout = FrameLayout::build_with_options(
            config.profile.max_static_grid_size(),
            palette,
            config.aspect,
        );
        let max_bytes = max_layout.net_payload_capacity(ecc);
        match select_static_grid_with_options(
            net_bytes,
            palette,
            config.aspect,
            ecc,
            config.profile,
        ) {
            Ok(layout) => Ok(CapacityEstimate {
                mode: config.mode(),
                profile: config.profile,
                ecc_level: ecc,
                raw_input_bytes: payload.len(),
                compressed_bytes: net_bytes,
                max_static_bytes: Some(max_bytes),
                fits_static: true,
                suggested_mode: None,
                estimated_grid_size: layout.grid_size,
                estimated_source_blocks_k: 1,
                estimated_scan_seconds: 0.25,
            }),
            Err(FocodeError::PayloadExceedsStaticCapacity { suggested_mode, .. }) => {
                Ok(CapacityEstimate {
                    mode: config.mode(),
                    profile: config.profile,
                    ecc_level: ecc,
                    raw_input_bytes: payload.len(),
                    compressed_bytes: net_bytes,
                    max_static_bytes: Some(max_bytes),
                    fits_static: false,
                    suggested_mode: Some(suggested_mode),
                    estimated_grid_size: config.profile.max_static_grid_size(),
                    estimated_source_blocks_k: 1,
                    estimated_scan_seconds: 0.0,
                })
            }
            Err(e) => Err(e),
        }
    }
}

/// Encode a payload into a single static 2D optical code (`MONO_STATIC` or `COLOR_STATIC`).
///
/// Enforces the Capacity Guard: returns `PayloadExceedsStaticCapacity` when the compressed
/// payload exceeds the profile's static grid limit, unless `config.auto_upgrade` is true
/// (which upgrades `MONO_STATIC -> COLOR_STATIC` if it fits).
pub fn encode_static(payload: &[u8], config: &EncodeConfig) -> Result<StaticEncodeResult> {
    if config.animation {
        return Err(FocodeError::Layout(
            "encode_static called with animation=true; use encode_stream instead".into(),
        ));
    }
    let packed = pack(payload, config.payload_kind)?;
    let comp = compress_adaptive(
        &packed,
        config.compression_level,
        config.dictionary.as_deref(),
    )?;
    let net_bytes = comp.data_with_checksum.len();
    let ecc = config.effective_ecc();

    let requested_palette = config.effective_palette();

    if config.modulation == ModulationKind::TriSquare {
        let max_n = config.profile.max_static_grid_size();
        let max_static_bytes = trisquare_net_payload_capacity(
            &FrameLayout::build_with_options(max_n, requested_palette, config.aspect),
            ecc,
        );
        let layout = select_trisquare_static_grid(net_bytes, requested_palette, config.aspect, ecc, max_n)
            .ok_or(FocodeError::PayloadExceedsStaticCapacity {
                actual_bytes: net_bytes,
                max_bytes: max_static_bytes,
                suggested_mode: OperatingMode::ColorAnimated,
            })?;
        let mut header = FrameHeader {
            magic_version: MAGIC_VERSION,
            is_color: requested_palette.is_color(),
            is_animated: false,
            ecc_level: ecc,
            compressed: comp.compressed,
            has_dict: comp.has_dict,
            structured_json: config.payload_kind == PayloadKind::StructuredJson,
            reserved_flag: false,
            grid_size: layout.grid_size,
            blocks_or_len_high: 0,
            droplet_or_len_low: 0,
        };
        header.set_trisquare(requested_palette, config.aspect);
        header.set_static_payload_len(net_bytes);
        let rs_interleaved = encode_interleaved(&comp.data_with_checksum, ecc)?;
        let image = render_trisquare_frame(
            &layout,
            &header,
            &rs_interleaved,
            0,
            config.cell_px.max(8),
            config.custom_palette.as_deref(),
        )?;
        return Ok(StaticEncodeResult {
            image,
            mode: OperatingMode::from_flags(requested_palette.is_color(), false),
            grid_size: layout.grid_size,
            raw_input_bytes: payload.len(),
            packed_bytes: packed.len(),
            compressed_bytes: net_bytes,
            compressed: comp.compressed,
            ecc_level: ecc,
            max_static_bytes,
        });
    }

    let (palette, layout) = match select_static_grid_with_options(
        net_bytes,
        requested_palette,
        config.aspect,
        ecc,
        config.profile,
    ) {
        Ok(l) => (requested_palette, l),
        Err(FocodeError::PayloadExceedsStaticCapacity {
            actual_bytes,
            max_bytes,
            suggested_mode,
        }) => {
            if config.auto_upgrade && requested_palette != PaletteMode::Colors8 {
                match select_static_grid_with_options(
                    net_bytes,
                    PaletteMode::Colors8,
                    config.aspect,
                    ecc,
                    config.profile,
                ) {
                    Ok(l) => (PaletteMode::Colors8, l),
                    Err(e) => return Err(e),
                }
            } else {
                return Err(FocodeError::PayloadExceedsStaticCapacity {
                    actual_bytes,
                    max_bytes,
                    suggested_mode,
                });
            }
        }
        Err(e) => return Err(e),
    };

    let mut header = FrameHeader {
        magic_version: MAGIC_VERSION,
        is_color: palette.is_color(),
        is_animated: false,
        ecc_level: ecc,
        compressed: comp.compressed,
        has_dict: comp.has_dict,
        structured_json: config.payload_kind == PayloadKind::StructuredJson,
        reserved_flag: false,
        grid_size: layout.grid_size,
        blocks_or_len_high: 0,
        droplet_or_len_low: 0,
    };
    header.set_aspect(config.aspect);
    header.set_palette(palette);
    header.set_static_payload_len(net_bytes);

    let rs_interleaved = encode_interleaved(&comp.data_with_checksum, ecc)?;
    let image = if config.modulation == ModulationKind::SpatialDark {
        render_frame_dark_anti_bloom(
            &layout,
            &header,
            &rs_interleaved,
            0,
            config.cell_px,
            config.custom_palette.as_deref(),
        )?
    } else {
        render_frame_with_palette(
            &layout,
            &header,
            &rs_interleaved,
            0,
            config.cell_px,
            config.custom_palette.as_deref(),
        )?
    };
    let max_static_bytes = FrameLayout::build_with_options(
        config.profile.max_static_grid_size(),
        palette,
        config.aspect,
    )
    .net_payload_capacity(ecc);

    Ok(StaticEncodeResult {
        image,
        mode: OperatingMode::from_flags(palette.is_color(), false),
        grid_size: layout.grid_size,
        raw_input_bytes: payload.len(),
        packed_bytes: packed.len(),
        compressed_bytes: net_bytes,
        compressed: comp.compressed,
        ecc_level: ecc,
        max_static_bytes,
    })
}

/// Metadata + lazy fountain frame generator for animated modes (`MONO_ANIMATED` / `COLOR_ANIMATED`).
pub struct AnimatedStreamEncoder {
    layout: FrameLayout,
    custom_palette: Option<Vec<[u8; 3]>>,
    modulation: ModulationKind,
    fountain: FountainEncoder,
    ecc_level: EccLevel,
    compressed: bool,
    has_dict: bool,
    structured_json: bool,
    cell_px: u32,
    fps: u8,
    raw_input_bytes: usize,
    packed_bytes: usize,
    compressed_bytes: usize,
    next_droplet_id: u16,
}

impl AnimatedStreamEncoder {
    pub fn mode(&self) -> OperatingMode {
        OperatingMode::from_flags(self.layout.is_color, true)
    }

    pub fn grid_size(&self) -> u16 {
        self.layout.grid_size
    }

    pub fn grid_dimensions(&self) -> (u16, u16) {
        (self.layout.grid_w, self.layout.grid_h)
    }

    pub fn source_blocks_k(&self) -> u16 {
        self.fountain.source_blocks_k()
    }

    pub fn symbol_size(&self) -> usize {
        self.fountain.symbol_size()
    }

    pub fn ecc_level(&self) -> EccLevel {
        self.ecc_level
    }

    pub fn fps(&self) -> u8 {
        self.fps
    }

    pub fn raw_input_bytes(&self) -> usize {
        self.raw_input_bytes
    }

    pub fn packed_bytes(&self) -> usize {
        self.packed_bytes
    }

    pub fn compressed_bytes(&self) -> usize {
        self.compressed_bytes
    }

    /// Render a specific deterministic droplet frame by `droplet_id`.
    pub fn render_droplet(&self, droplet_id: u16) -> Result<RgbImage> {
        let sym = self.fountain.droplet(droplet_id);
        let crc = crc16_ccitt(&sym);
        let mut frame_data = Vec::with_capacity(sym.len() + 2);
        frame_data.extend_from_slice(&sym);
        frame_data.extend_from_slice(&crc.to_le_bytes());

        let rs_interleaved = encode_interleaved(&frame_data, self.ecc_level)?;
        let mut header = FrameHeader {
            magic_version: MAGIC_VERSION,
            is_color: self.layout.is_color,
            is_animated: true,
            ecc_level: self.ecc_level,
            compressed: self.compressed,
            has_dict: self.has_dict,
            structured_json: self.structured_json,
            reserved_flag: false,
            grid_size: self.layout.grid_size,
            blocks_or_len_high: self.fountain.source_blocks_k(),
            droplet_or_len_low: droplet_id,
        };
        if self.modulation == ModulationKind::TriSquare {
            header.set_trisquare(self.layout.palette, self.layout.aspect);
            render_trisquare_frame(
                &self.layout,
                &header,
                &rs_interleaved,
                droplet_id as u32,
                self.cell_px.max(8),
                self.custom_palette.as_deref(),
            )
        } else if self.modulation == ModulationKind::SpatialDark {
            header.set_aspect(self.layout.aspect);
            header.set_palette(self.layout.palette);
            render_frame_dark_anti_bloom(
                &self.layout,
                &header,
                &rs_interleaved,
                droplet_id as u32,
                self.cell_px,
                self.custom_palette.as_deref(),
            )
        } else {
            header.set_aspect(self.layout.aspect);
            header.set_palette(self.layout.palette);
            render_frame_with_palette(
                &self.layout,
                &header,
                &rs_interleaved,
                droplet_id as u32,
                self.cell_px,
                self.custom_palette.as_deref(),
            )
        }
    }

    /// Render the next droplet in the infinite fountain stream and advance `droplet_id`.
    pub fn next_frame(&mut self) -> Result<(u16, RgbImage)> {
        let id = self.next_droplet_id;
        self.next_droplet_id = self.next_droplet_id.wrapping_add(1);
        let img = self.render_droplet(id)?;
        Ok((id, img))
    }
}

impl Iterator for AnimatedStreamEncoder {
    type Item = Result<(u16, RgbImage)>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(self.next_frame())
    }
}

/// Create an animated RaptorQ fountain stream encoder (`MONO_ANIMATED` or `COLOR_ANIMATED`).
pub fn encode_stream(payload: &[u8], config: &EncodeConfig) -> Result<AnimatedStreamEncoder> {
    let packed = pack(payload, config.payload_kind)?;
    let comp = compress_adaptive(
        &packed,
        config.compression_level,
        config.dictionary.as_deref(),
    )?;
    let ecc = config.effective_ecc();
    let palette = config.effective_palette();
    let (layout, sym_cap) = if config.modulation == ModulationKind::TriSquare {
        let l = select_adaptive_trisquare_animated_grid(
            comp.data_with_checksum.len(),
            palette,
            config.aspect,
            ecc,
            config.effective_animated_grid(),
        );
        let cap = trisquare_animated_symbol_capacity(&l, ecc);
        (l, cap)
    } else {
        let l = select_adaptive_animated_grid(
            comp.data_with_checksum.len(),
            palette,
            config.aspect,
            ecc,
            config.effective_animated_grid(),
        );
        let cap = l.animated_symbol_capacity(ecc);
        (l, cap)
    };
    let fountain = FountainEncoder::new(&comp.data_with_checksum, sym_cap)?;

    Ok(AnimatedStreamEncoder {
        layout,
        custom_palette: config.custom_palette.clone(),
        modulation: config.modulation,
        fountain,
        ecc_level: ecc,
        compressed: comp.compressed,
        has_dict: comp.has_dict,
        structured_json: config.payload_kind == PayloadKind::StructuredJson,
        cell_px: config.cell_px,
        fps: config.fps,
        raw_input_bytes: payload.len(),
        packed_bytes: packed.len(),
        compressed_bytes: comp.data_with_checksum.len(),
        next_droplet_id: 0,
    })
}
