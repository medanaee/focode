use crate::config::{AspectRatio, EccLevel, OperatingMode, PaletteMode, PayloadKind, PhysicalProfile};
use crate::ecc::{crc16_ccitt, rs_max_data_bytes, ReedSolomon};
use crate::error::{FocodeError, Result};
use serde::{Deserialize, Serialize};

pub const MAGIC_VERSION: u8 = 0x0A; // 4-bit version/magic identifier (Spatial Square)
pub const MAGIC_COLORS3: u8 = 0x0E; // 4-bit magic identifier for 3-color Spatial frames (aspect in is_color/reserved_flag)
pub const MAGIC_COLORS5: u8 = 0x06; // 4-bit magic identifier for 5-color Spatial frames (aspect in is_color/reserved_flag)
pub const MAGIC_TRISQUARE_SQUARE: u8 = 0x0D; // TriSquare 5-shape Square 1:1 (2/4/6/8c in is_color/reserved_flag)
pub const MAGIC_TRISQUARE_LANDSCAPE: u8 = 0x0F; // TriSquare 5-shape Landscape 16:9 (2/4/6/8c in is_color/reserved_flag)
pub const MAGIC_TRISQUARE_PORTRAIT: u8 = 0x09; // TriSquare 5-shape Portrait 9:16 (2/4/6/8c in is_color/reserved_flag)
pub const MAGIC_TRISQUARE_COLORS3: u8 = 0x08; // TriSquare 5-shape 3-color (aspect in is_color/reserved_flag)
pub const MAGIC_TRISQUARE_COLORS5: u8 = 0x07; // TriSquare 5-shape 5-color (aspect in is_color/reserved_flag)
pub const QUIET_ZONE: u32 = 4;
pub const ALIGNMENT_STEP: u16 = 24;
pub const HEADER_X: u16 = 0;
pub const HEADER_Y: u16 = 8;
pub const HEADER_W: u16 = 32;
pub const HEADER_H: u16 = 6; // 32 * 6 = 192 bits = 24 bytes = RS(24, 8)
/// Height (in cells) of the dynamic bottom color palette reference strip (when palette > 2 colors).
pub const REF_BAR_HEIGHT: u16 = 2;
/// Width (in cells) of each swatch in the bottom color palette reference strip.
pub const REF_SWATCH_WIDTH: u16 = 2;

/// 2-color monochrome palette (1.00 bit/cell).
pub const PALETTE_2: [[u8; 3]; 2] = [
    [0, 0, 0],       // 0: Black
    [255, 255, 255], // 1: White
];

/// 3-color high-contrast ternary palette (1.50 bits/cell, 2 cells = 3 bits).
pub const PALETTE_3: [[u8; 3]; 3] = [
    [0, 0, 0],       // 0: Black
    [224, 16, 32],   // 1: Crimson Red
    [255, 255, 255], // 2: White
];

/// 4-color CIELAB-maximin palette (2.00 bits/cell, min DeltaE >= 100: Black, Indigo, Neon Green, White).
pub const PALETTE_4: [[u8; 3]; 4] = [
    [0, 0, 0],       // 00: Black        #000000
    [75, 40, 251],   // 01: Indigo       #4B28FB
    [0, 255, 64],    // 10: Neon Green   #00FF40
    [255, 255, 255], // 11: White        #FFFFFF
];

/// 5-color RGB + B/W palette (2.25 bits/cell: Black, White, Red, Green, Camera-Friendly Bright Blue).
pub const PALETTE_5: [[u8; 3]; 5] = [
    [0, 0, 0],       // 0: Black       #000000
    [255, 255, 255], // 1: White       #FFFFFF
    [255, 0, 0],     // 2: Red         #FF0000
    [0, 255, 0],     // 3: Green       #00FF00
    [40, 80, 255],   // 4: Bright Blue #2850FF (higher luminance on IPS/Bayer sensors than #0000FF)
];

/// 6-color high-separation optical palette (2.50 bits/cell: Black, White, Mint, Azure, Red, Violet-Magenta).
pub const PALETTE_6: [[u8; 3]; 6] = [
    [0, 0, 0],       // 0: Black          #000000
    [255, 255, 255], // 1: White          #FFFFFF
    [0, 255, 157],   // 2: Mint Green     #00FF9D
    [6, 159, 254],   // 3: Vivid Azure    #069FFE
    [255, 0, 0],     // 4: Pure Red       #FF0000
    [219, 41, 255],  // 5: Violet-Magenta #DB29FF
];

/// 8-color ISO/IEC 23634 (JAB Code) RGB cube corners palette (3.00 bits/cell).
/// Black, Blue, Green, Cyan, Red, Magenta, Yellow, White.
pub const PALETTE_8: [[u8; 3]; 8] = [
    [0, 0, 0],       // 000: Black   #000000
    [0, 0, 255],     // 001: Blue    #0000FF
    [0, 255, 0],     // 010: Green   #00FF00
    [0, 255, 255],   // 011: Cyan    #00FFFF
    [255, 0, 0],     // 100: Red     #FF0000
    [255, 0, 255],   // 101: Magenta #FF00FF
    [255, 255, 0],   // 110: Yellow  #FFFF00
    [255, 255, 255], // 111: White   #FFFFFF
];

/// Return the nominal RGB slice for a `PaletteMode`.
/// Note: the decoder NEVER relies on these fixed RGB values; it dynamically reads the
/// actual printed/displayed colors from the Bottom Reference Strip and local calibration patches!
pub fn palette_rgb(mode: PaletteMode) -> &'static [[u8; 3]] {
    match mode {
        PaletteMode::Colors2 => &PALETTE_2,
        PaletteMode::Colors3 => &PALETTE_3,
        PaletteMode::Colors4 => &PALETTE_4,
        PaletteMode::Colors5 => &PALETTE_5,
        PaletteMode::Colors6 => &PALETTE_6,
        PaletteMode::Colors8 => &PALETTE_8,
    }
}

/// Legacy alias kept for compatibility.
pub const RGB_CUBE_PALETTE: [[u8; 3]; 8] = PALETTE_8;

/// Hardened 64-bit frame metadata header (always rendered monochrome with RS(24, 8)).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FrameHeader {
    pub magic_version: u8,     // 4 bits
    pub is_color: bool,        // 1 bit
    pub is_animated: bool,     // 1 bit
    pub ecc_level: EccLevel,   // 2 bits
    pub compressed: bool,      // flags bit 0
    pub has_dict: bool,        // flags bit 1
    pub structured_json: bool, // flags bit 2
    pub reserved_flag: bool,   // flags bit 3
    pub grid_size: u16,        // 10 bits (up to 1023)
    /// In animated mode: source_blocks_K (10 bits).
    /// In static mode: high 10 bits of payload_len (26-bit total length).
    pub blocks_or_len_high: u16, // 10 bits
    /// In animated mode: droplet_id (16 bits).
    /// In static mode: low 16 bits of payload_len.
    pub droplet_or_len_low: u16, // 16 bits
}

impl FrameHeader {
    pub fn is_trisquare(&self) -> bool {
        matches!(
            self.magic_version,
            MAGIC_TRISQUARE_SQUARE
                | MAGIC_TRISQUARE_LANDSCAPE
                | MAGIC_TRISQUARE_PORTRAIT
                | MAGIC_TRISQUARE_COLORS3
                | MAGIC_TRISQUARE_COLORS5
        )
    }

    pub fn set_trisquare(&mut self, palette: PaletteMode, aspect: AspectRatio) {
        if palette == PaletteMode::Colors3 || palette == PaletteMode::Colors5 {
            self.magic_version = if palette == PaletteMode::Colors3 {
                MAGIC_TRISQUARE_COLORS3
            } else {
                MAGIC_TRISQUARE_COLORS5
            };
            match aspect {
                AspectRatio::Square => {
                    self.is_color = false;
                    self.reserved_flag = false;
                }
                AspectRatio::Landscape => {
                    self.is_color = true;
                    self.reserved_flag = false;
                }
                AspectRatio::Portrait => {
                    self.is_color = false;
                    self.reserved_flag = true;
                }
            }
        } else {
            self.magic_version = match aspect {
                AspectRatio::Square => MAGIC_TRISQUARE_SQUARE,
                AspectRatio::Landscape => MAGIC_TRISQUARE_LANDSCAPE,
                AspectRatio::Portrait => MAGIC_TRISQUARE_PORTRAIT,
            };
            match palette {
                PaletteMode::Colors2 => {
                    self.is_color = false;
                    self.reserved_flag = false;
                }
                PaletteMode::Colors4 => {
                    self.is_color = true;
                    self.reserved_flag = true;
                }
                PaletteMode::Colors6 => {
                    self.is_color = false;
                    self.reserved_flag = true;
                }
                PaletteMode::Colors8 => {
                    self.is_color = true;
                    self.reserved_flag = false;
                }
                PaletteMode::Colors3 | PaletteMode::Colors5 => unreachable!(),
            }
        }
    }

    pub fn palette(&self) -> PaletteMode {
        if self.magic_version == MAGIC_COLORS3 || self.magic_version == MAGIC_TRISQUARE_COLORS3 {
            return PaletteMode::Colors3;
        }
        if self.magic_version == MAGIC_COLORS5 || self.magic_version == MAGIC_TRISQUARE_COLORS5 {
            return PaletteMode::Colors5;
        }
        // Encode 2-bit palette mode in (is_color, reserved_flag):
        // (false, false) => 2 colors (mono)
        // (true,  true)  => 4 colors
        // (false, true)  => 6 colors
        // (true,  false) => 8 colors (backward-compatible with original is_color=true, reserved=false!)
        match (self.is_color, self.reserved_flag) {
            (false, false) => PaletteMode::Colors2,
            (true, true) => PaletteMode::Colors4,
            (false, true) => PaletteMode::Colors6,
            (true, false) => PaletteMode::Colors8,
        }
    }

    pub fn set_palette(&mut self, p: PaletteMode) {
        let cur_aspect = self.aspect();
        let is_special = matches!(self.magic_version, MAGIC_COLORS3 | MAGIC_COLORS5);
        match p {
            PaletteMode::Colors3 | PaletteMode::Colors5 => {
                self.magic_version = if p == PaletteMode::Colors3 {
                    MAGIC_COLORS3
                } else {
                    MAGIC_COLORS5
                };
                match cur_aspect {
                    AspectRatio::Square => {
                        self.is_color = false;
                        self.reserved_flag = false;
                    }
                    AspectRatio::Landscape => {
                        self.is_color = true;
                        self.reserved_flag = false;
                    }
                    AspectRatio::Portrait => {
                        self.is_color = false;
                        self.reserved_flag = true;
                    }
                }
            }
            PaletteMode::Colors2 => {
                if is_special {
                    self.magic_version = cur_aspect.magic_version();
                }
                self.is_color = false;
                self.reserved_flag = false;
            }
            PaletteMode::Colors4 => {
                if is_special {
                    self.magic_version = cur_aspect.magic_version();
                }
                self.is_color = true;
                self.reserved_flag = true;
            }
            PaletteMode::Colors6 => {
                if is_special {
                    self.magic_version = cur_aspect.magic_version();
                }
                self.is_color = false;
                self.reserved_flag = true;
            }
            PaletteMode::Colors8 => {
                if is_special {
                    self.magic_version = cur_aspect.magic_version();
                }
                self.is_color = true;
                self.reserved_flag = false;
            }
        }
    }

    pub fn aspect(&self) -> AspectRatio {
        if matches!(
            self.magic_version,
            MAGIC_COLORS3 | MAGIC_COLORS5 | MAGIC_TRISQUARE_COLORS3 | MAGIC_TRISQUARE_COLORS5
        ) {
            return match (self.is_color, self.reserved_flag) {
                (true, false) => AspectRatio::Landscape,
                (false, true) => AspectRatio::Portrait,
                _ => AspectRatio::Square,
            };
        }
        match self.magic_version {
            MAGIC_TRISQUARE_SQUARE => AspectRatio::Square,
            MAGIC_TRISQUARE_LANDSCAPE => AspectRatio::Landscape,
            MAGIC_TRISQUARE_PORTRAIT => AspectRatio::Portrait,
            _ => AspectRatio::from_magic_version(self.magic_version).unwrap_or(AspectRatio::Square),
        }
    }

    pub fn set_aspect(&mut self, aspect: AspectRatio) {
        if matches!(self.magic_version, MAGIC_COLORS3 | MAGIC_COLORS5) {
            match aspect {
                AspectRatio::Square => {
                    self.is_color = false;
                    self.reserved_flag = false;
                }
                AspectRatio::Landscape => {
                    self.is_color = true;
                    self.reserved_flag = false;
                }
                AspectRatio::Portrait => {
                    self.is_color = false;
                    self.reserved_flag = true;
                }
            }
        } else {
            self.magic_version = aspect.magic_version();
        }
    }

    pub fn dimensions(&self) -> (u16, u16) {
        self.aspect().dimensions(self.grid_size)
    }

    pub fn mode(&self) -> OperatingMode {
        OperatingMode::from_flags(self.palette().is_color(), self.is_animated)
    }

    pub fn payload_kind(&self) -> PayloadKind {
        if self.structured_json {
            PayloadKind::StructuredJson
        } else {
            PayloadKind::RawBytes
        }
    }

    pub fn static_payload_len(&self) -> usize {
        (((self.blocks_or_len_high as usize) & 0x03FF) << 16)
            | (self.droplet_or_len_low as usize)
    }

    pub fn set_static_payload_len(&mut self, len: usize) {
        self.blocks_or_len_high = ((len >> 16) & 0x03FF) as u16;
        self.droplet_or_len_low = (len & 0xFFFF) as u16;
    }

    pub fn source_blocks_k(&self) -> u16 {
        self.blocks_or_len_high & 0x03FF
    }

    pub fn droplet_id(&self) -> u16 {
        self.droplet_or_len_low
    }

    /// Serialize to 8 bytes (64 bits) including trailing 16-bit header CRC.
    pub fn to_bytes(&self) -> [u8; 8] {
        let mut raw = [0u8; 8];
        let b0 = ((self.magic_version & 0x0F) << 4)
            | (u8::from(self.is_color) << 3)
            | (u8::from(self.is_animated) << 2)
            | (self.ecc_level.to_bits() & 0x03);

        let flags = u8::from(self.compressed)
            | (u8::from(self.has_dict) << 1)
            | (u8::from(self.structured_json) << 2)
            | (u8::from(self.reserved_flag) << 3);

        let n = self.grid_size & 0x03FF;
        let k = self.blocks_or_len_high & 0x03FF;
        let d = self.droplet_or_len_low;

        // Pack:
        // byte 0: [magic(4) | color(1) | anim(1) | ecc(2)]
        // byte 1: [flags(4) | n_hi(4)]
        // byte 2: [n_lo(6)  | k_hi(2)]
        // byte 3: [k_lo(8)]
        // byte 4..6: droplet_or_len_low (u16 BE)
        // byte 6..8: header_crc16 (u16 BE)
        raw[0] = b0;
        raw[1] = (flags << 4) | ((n >> 6) as u8 & 0x0F);
        raw[2] = (((n & 0x3F) as u8) << 2) | ((k >> 8) as u8 & 0x03);
        raw[3] = (k & 0xFF) as u8;
        raw[4] = (d >> 8) as u8;
        raw[5] = (d & 0xFF) as u8;

        let crc = crc16_ccitt(&raw[..6]);
        raw[6] = (crc >> 8) as u8;
        raw[7] = (crc & 0xFF) as u8;
        raw
    }

    pub fn from_bytes(raw: &[u8; 8]) -> Result<Self> {
        let expected_crc = u16::from_be_bytes([raw[6], raw[7]]);
        let actual_crc = crc16_ccitt(&raw[..6]);
        if expected_crc != actual_crc {
            return Err(FocodeError::InvalidHeader(format!(
                "header CRC mismatch: expected 0x{expected_crc:04x}, got 0x{actual_crc:04x}"
            )));
        }

        let magic_version = (raw[0] >> 4) & 0x0F;
        if AspectRatio::from_magic_version(magic_version).is_none()
            && !matches!(
                magic_version,
                MAGIC_COLORS3
                    | MAGIC_COLORS5
                    | MAGIC_TRISQUARE_COLORS3
                    | MAGIC_TRISQUARE_COLORS5
                    | MAGIC_TRISQUARE_SQUARE
                    | MAGIC_TRISQUARE_LANDSCAPE
                    | MAGIC_TRISQUARE_PORTRAIT
            )
        {
            return Err(FocodeError::InvalidHeader(format!(
                "unsupported magic/version: 0x{magic_version:x}"
            )));
        }
        let is_color = ((raw[0] >> 3) & 1) != 0;
        let is_animated = ((raw[0] >> 2) & 1) != 0;
        let ecc_level = EccLevel::from_bits(raw[0] & 0x03)
            .ok_or_else(|| FocodeError::InvalidHeader("invalid ECC level bits".into()))?;

        let flags = (raw[1] >> 4) & 0x0F;
        let compressed = (flags & 1) != 0;
        let has_dict = (flags & 2) != 0;
        let structured_json = (flags & 4) != 0;
        let reserved_flag = (flags & 8) != 0;

        let grid_size = (((raw[1] & 0x0F) as u16) << 6) | ((raw[2] >> 2) as u16);
        if grid_size < 40 || grid_size > 1023 {
            return Err(FocodeError::InvalidHeader(format!(
                "invalid grid_size: {grid_size}"
            )));
        }
        let blocks_or_len_high = (((raw[2] & 0x03) as u16) << 8) | (raw[3] as u16);
        let droplet_or_len_low = u16::from_be_bytes([raw[4], raw[5]]);

        Ok(Self {
            magic_version,
            is_color,
            is_animated,
            ecc_level,
            compressed,
            has_dict,
            structured_json,
            reserved_flag,
            grid_size,
            blocks_or_len_high,
            droplet_or_len_low,
        })
    }

    /// Encode header with RS(24, 8) -> 24 bytes (192 bits).
    pub fn encode_rs(&self) -> Result<[u8; 24]> {
        let rs = ReedSolomon::new(16);
        let cw = rs.encode(&self.to_bytes())?;
        let mut out = [0u8; 24];
        out.copy_from_slice(&cw);
        Ok(out)
    }

    /// Decode 24-byte RS(24, 8) codeword (with optional erasures) into a validated `FrameHeader`.
    pub fn decode_rs(codeword: &[u8; 24], erasures: &[usize]) -> Result<Self> {
        let rs = ReedSolomon::new(16);
        let (raw_vec, _) = rs.decode(codeword, erasures)?;
        let mut raw = [0u8; 8];
        raw.copy_from_slice(&raw_vec);
        Self::from_bytes(&raw)
    }
}

/// Role of each cell in the `N x N` grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CellRole {
    FinderBlack,
    FinderWhite,
    Header(u16), // bit index 0..192
    AlignmentBlack,
    AlignmentWhite,
    ColorPatch(u8), // color index 0..8
    Data,
}

/// A distributed local color calibration patch anchored near an alignment node.
#[derive(Debug, Clone, Copy)]
pub struct ColorPatchAnchor {
    pub node_x: u16,
    pub node_y: u16,
    /// Top-left cell of the patch (`patch_w x patch_h` = `color_count` cells).
    pub origin_x: u16,
    pub origin_y: u16,
    pub patch_w: u16,
    pub patch_h: u16,
}

/// One swatch in the dynamic Bottom Color Palette Reference Strip (placed along the bottom border
/// between the Bottom-Left and Bottom-Right finders so every color class is measured dynamically
/// under the actual print/lighting/screen conditions).
#[derive(Debug, Clone, Copy)]
pub struct RefBarSwatch {
    pub color_idx: u8,
    pub origin_x: u16,
    pub origin_y: u16,
    pub width: u16,
    pub height: u16,
}

/// Complete deterministic geometric layout for a `grid_w x grid_h` frame (supports 1:1, 16:9, 9:16).
#[derive(Debug, Clone)]
pub struct FrameLayout {
    /// Nominal minor dimension stored in the header (`grid_size`).
    pub grid_size: u16,
    pub grid_w: u16,
    pub grid_h: u16,
    pub aspect: AspectRatio,
    pub is_color: bool,
    pub palette: PaletteMode,
    /// Mesh anchor coordinates along X (including corner finder centers at 3 and grid_w-4).
    pub mesh_coords_x: Vec<u16>,
    /// Mesh anchor coordinates along Y (including corner finder centers at 3 and grid_h-4).
    pub mesh_coords_y: Vec<u16>,
    /// Interior alignment marker centers (excluding the 4 corner finders).
    pub alignment_nodes: Vec<(u16, u16)>,
    /// Distributed local color calibration patches (empty when `palette == Colors2`).
    pub color_patches: Vec<ColorPatchAnchor>,
    /// Dynamic Bottom Color Palette Reference Bar swatches (empty when `palette == Colors2`).
    pub ref_bar_swatches: Vec<RefBarSwatch>,
    /// Row-major `grid_h * grid_w` cell map.
    pub roles: Vec<CellRole>,
    /// Ordered list of `(x, y)` coordinates of all `CellRole::Data` cells.
    pub data_cells: Vec<(u16, u16)>,
}

fn build_axis_mesh(dim: u16) -> Vec<u16> {
    let last = dim - 4;
    let mut coords = vec![3u16];
    let mut cur = 3 + ALIGNMENT_STEP;
    while cur + 12 <= last {
        coords.push(cur);
        cur += ALIGNMENT_STEP;
    }
    if *coords.last().unwrap() != last {
        coords.push(last);
    }
    coords
}

impl FrameLayout {
    pub fn build(grid_size: u16, is_color: bool) -> Self {
        Self::build_with_options(
            grid_size,
            if is_color {
                PaletteMode::Colors8
            } else {
                PaletteMode::Colors2
            },
            AspectRatio::Square,
        )
    }

    pub fn build_with_palette(grid_size: u16, palette: PaletteMode) -> Self {
        Self::build_with_options(grid_size, palette, AspectRatio::Square)
    }

    pub fn build_with_options(grid_size: u16, palette: PaletteMode, aspect: AspectRatio) -> Self {
        let (grid_w, grid_h) = aspect.dimensions(grid_size);
        let is_color = palette.is_color();
        let color_count = palette.color_count();
        let w = grid_w as usize;
        let h = grid_h as usize;
        let mut roles = vec![CellRole::Data; w * h];

        let set_role = |roles: &mut [CellRole], x: u16, y: u16, role: CellRole| {
            if x < grid_w && y < grid_h {
                roles[y as usize * w + x as usize] = role;
            }
        };

        // 1. Place 4 Asymmetric Corner Finders (7x7 + 1-cell white separator = 8x8 reserved).
        let corners = [
            (0u16, 0u16, false),                  // Top-Left (standard)
            (grid_w - 7, 0u16, false),            // Top-Right (standard)
            (0u16, grid_h - 7, false),            // Bottom-Left (standard)
            (grid_w - 7, grid_h - 7, true),       // Bottom-Right (distinct inverted center)
        ];

        for &(cx, cy, _) in &corners {
            let x0 = cx.saturating_sub(1);
            let y0 = cy.saturating_sub(1);
            let x1 = (cx + 7).min(grid_w - 1);
            let y1 = (cy + 7).min(grid_h - 1);
            for y in y0..=y1 {
                for x in x0..=x1 {
                    set_role(&mut roles, x, y, CellRole::FinderWhite);
                }
            }
        }

        for &(cx, cy, is_br) in &corners {
            for dy in 0..7u16 {
                for dx in 0..7u16 {
                    let is_black = if !is_br {
                        let on_outer = dx == 0 || dx == 6 || dy == 0 || dy == 6;
                        let in_center = (2..=4).contains(&dx) && (2..=4).contains(&dy);
                        on_outer || in_center
                    } else {
                        let on_outer = dx == 0 || dx == 6 || dy == 0 || dy == 6;
                        let is_dot = dx == 3 && dy == 3;
                        on_outer || is_dot
                    };
                    set_role(
                        &mut roles,
                        cx + dx,
                        cy + dy,
                        if is_black {
                            CellRole::FinderBlack
                        } else {
                            CellRole::FinderWhite
                        },
                    );
                }
            }
        }

        // 2. Hardened Monochrome Header strip below Top-Left finder: 32x6 = 192 bits.
        let mut bit_idx = 0u16;
        for dy in 0..HEADER_H {
            for dx in 0..HEADER_W {
                set_role(&mut roles, HEADER_X + dx, HEADER_Y + dy, CellRole::Header(bit_idx));
                bit_idx += 1;
            }
        }

        // 3. Dynamic Bottom Color Palette Reference Strip (y = grid_h-2..grid_h, x = 9..grid_w-9).
        let mut ref_bar_swatches = Vec::new();
        if is_color {
            let bar_y = grid_h - REF_BAR_HEIGHT;
            let mut x = 9u16;
            let mut c_idx = 0usize;
            while x + REF_SWATCH_WIDTH <= grid_w - 9 {
                let mut clear = true;
                for dy in 0..REF_BAR_HEIGHT {
                    for dx in 0..REF_SWATCH_WIDTH {
                        if roles[(bar_y + dy) as usize * w + (x + dx) as usize] != CellRole::Data {
                            clear = false;
                        }
                    }
                }
                if clear {
                    let color_u8 = (c_idx % color_count) as u8;
                    for dy in 0..REF_BAR_HEIGHT {
                        for dx in 0..REF_SWATCH_WIDTH {
                            set_role(&mut roles, x + dx, bar_y + dy, CellRole::ColorPatch(color_u8));
                        }
                    }
                    ref_bar_swatches.push(RefBarSwatch {
                        color_idx: color_u8,
                        origin_x: x,
                        origin_y: bar_y,
                        width: REF_SWATCH_WIDTH,
                        height: REF_BAR_HEIGHT,
                    });
                    c_idx += 1;
                }
                x += REF_SWATCH_WIDTH;
            }
        }

        // 4. Internal Alignment Mesh coordinates spaced by S = 24 on X and Y independently.
        let mesh_coords_x = build_axis_mesh(grid_w);
        let mesh_coords_y = build_axis_mesh(grid_h);
        let last_x = grid_w - 4;
        let last_y = grid_h - 4;

        let mut alignment_nodes = Vec::new();
        for &ay in &mesh_coords_y {
            for &ax in &mesh_coords_x {
                let is_corner = (ax == 3 || ax == last_x) && (ay == 3 || ay == last_y);
                if is_corner {
                    continue;
                }
                let mut clear = true;
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let x = (ax as i32 + dx) as u16;
                        let y = (ay as i32 + dy) as u16;
                        if roles[y as usize * w + x as usize] != CellRole::Data {
                            clear = false;
                        }
                    }
                }
                if !clear {
                    continue;
                }
                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        let x = (ax as i32 + dx) as u16;
                        let y = (ay as i32 + dy) as u16;
                        let role = if dx == 0 && dy == 0 {
                            CellRole::AlignmentWhite
                        } else {
                            CellRole::AlignmentBlack
                        };
                        set_role(&mut roles, x, y, role);
                    }
                }
                alignment_nodes.push((ax, ay));
            }
        }

        // 5. Distributed Local Color Calibration Patches (ONLY when palette > 2 colors).
        let mut color_patches = Vec::new();
        if is_color {
            let (patch_w, patch_h) = if color_count == 3 || color_count == 5 {
                (color_count as u16, 1u16)
            } else {
                ((color_count / 2) as u16, 2u16)
            };
            for &(ax, ay) in &alignment_nodes {
                let candidates: [(i32, i32); 4] = [
                    (ax as i32 + 2, ay as i32 - 1),
                    (ax as i32 - (patch_w as i32 + 1), ay as i32 - 1),
                    (ax as i32 - 1, ay as i32 + 2),
                    (ax as i32 - 1, ay as i32 - 3),
                ];
                for (ox, oy) in candidates {
                    if ox < 0
                        || oy < 0
                        || ox + patch_w as i32 > grid_w as i32
                        || oy + patch_h as i32 > grid_h as i32
                    {
                        continue;
                    }
                    let ox = ox as u16;
                    let oy = oy as u16;
                    let mut clear = true;
                    for dy in 0..patch_h {
                        for dx in 0..patch_w {
                            if roles[(oy + dy) as usize * w + (ox + dx) as usize] != CellRole::Data
                            {
                                clear = false;
                            }
                        }
                    }
                    if clear {
                        for dy in 0..patch_h {
                            for dx in 0..patch_w {
                                let color_idx = (dy * patch_w + dx) as u8;
                                set_role(&mut roles, ox + dx, oy + dy, CellRole::ColorPatch(color_idx));
                            }
                        }
                        color_patches.push(ColorPatchAnchor {
                            node_x: ax,
                            node_y: ay,
                            origin_x: ox,
                            origin_y: oy,
                            patch_w,
                            patch_h,
                        });
                        break;
                    }
                }
            }
        }

        let mut data_cells = Vec::with_capacity(w * h);
        for y in 0..grid_h {
            for x in 0..grid_w {
                if roles[y as usize * w + x as usize] == CellRole::Data {
                    data_cells.push((x, y));
                }
            }
        }

        Self {
            grid_size,
            grid_w,
            grid_h,
            aspect,
            is_color,
            palette,
            mesh_coords_x,
            mesh_coords_y,
            alignment_nodes,
            color_patches,
            ref_bar_swatches,
            roles,
            data_cells,
        }
    }

    /// Raw byte capacity of the data region before ECC.
    pub fn raw_byte_capacity(&self) -> usize {
        self.palette.bits_for_cells(self.data_cells.len()) / 8
    }

    /// Maximum net payload bytes that fit inside this frame after Reed-Solomon ECC.
    pub fn net_payload_capacity(&self, ecc: EccLevel) -> usize {
        rs_max_data_bytes(self.raw_byte_capacity(), ecc)
    }

    /// Maximum net payload bytes for an animated droplet (subtracts 2 bytes for `frame_crc16`).
    pub fn animated_symbol_capacity(&self, ecc: EccLevel) -> usize {
        self.net_payload_capacity(ecc).saturating_sub(2)
    }
}

/// Choose the smallest valid grid size `N` (multiple of 4, >= 48) that fits `net_bytes`
/// under the selected static profile and palette, or return `PayloadExceedsStaticCapacity`.
pub fn select_static_grid(
    net_bytes: usize,
    is_color: bool,
    ecc: EccLevel,
    profile: PhysicalProfile,
) -> Result<FrameLayout> {
    select_static_grid_with_palette(
        net_bytes,
        if is_color {
            PaletteMode::Colors8
        } else {
            PaletteMode::Colors2
        },
        ecc,
        profile,
    )
}

pub fn select_static_grid_with_palette(
    net_bytes: usize,
    palette: PaletteMode,
    ecc: EccLevel,
    profile: PhysicalProfile,
) -> Result<FrameLayout> {
    select_static_grid_with_options(net_bytes, palette, AspectRatio::Square, ecc, profile)
}

pub fn select_static_grid_with_options(
    net_bytes: usize,
    palette: PaletteMode,
    aspect: AspectRatio,
    ecc: EccLevel,
    profile: PhysicalProfile,
) -> Result<FrameLayout> {
    let max_n = profile.max_static_grid_size();
    let max_layout = FrameLayout::build_with_options(max_n, palette, aspect);
    let max_bytes = max_layout.net_payload_capacity(ecc);

    if net_bytes > max_bytes {
        let suggested_mode = if palette != PaletteMode::Colors8 {
            let color8_max = FrameLayout::build_with_options(max_n, PaletteMode::Colors8, aspect)
                .net_payload_capacity(ecc);
            if net_bytes <= color8_max {
                OperatingMode::ColorStatic
            } else {
                OperatingMode::ColorAnimated
            }
        } else {
            OperatingMode::ColorAnimated
        };
        return Err(FocodeError::PayloadExceedsStaticCapacity {
            actual_bytes: net_bytes,
            max_bytes,
            suggested_mode,
        });
    }

    // Binary search over multiples of 4 in [48..=max_n].
    let mut lo = 12u16; // 48 / 4
    let mut hi = max_n / 4;
    let mut best = max_layout;
    while lo <= hi {
        let mid = (lo + hi) / 2;
        let n = mid * 4;
        let candidate = FrameLayout::build_with_options(n, palette, aspect);
        if candidate.net_payload_capacity(ecc) >= net_bytes {
            best = candidate;
            if mid == 12 {
                break;
            }
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
    }
    Ok(best)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_rs_roundtrip() {
        let mut h = FrameHeader {
            magic_version: MAGIC_VERSION,
            is_color: true,
            is_animated: false,
            ecc_level: EccLevel::Medium,
            compressed: true,
            has_dict: false,
            structured_json: true,
            reserved_flag: false,
            grid_size: 220,
            blocks_or_len_high: 0,
            droplet_or_len_low: 0,
        };
        h.set_static_payload_len(13_850);
        let mut cw = h.encode_rs().unwrap();
        // Flip 7 bytes out of 24
        for i in 0..7 {
            cw[i * 3] ^= 0xFF;
        }
        let decoded = FrameHeader::decode_rs(&cw, &[]).unwrap();
        assert_eq!(h, decoded);
        assert_eq!(decoded.static_payload_len(), 13_850);
    }

    #[test]
    fn capacity_matches_spec_targets() {
        let mono_phone = FrameLayout::build(220, false);
        let color_phone = FrameLayout::build(220, true);
        let mono_ultra = FrameLayout::build(360, false);
        let color_ultra = FrameLayout::build(360, true);

        let mp = mono_phone.net_payload_capacity(EccLevel::Medium);
        let cp = color_phone.net_payload_capacity(EccLevel::Medium);
        let mu = mono_ultra.net_payload_capacity(EccLevel::Medium);
        let cu = color_ultra.net_payload_capacity(EccLevel::Medium);

        assert!(mp >= 4600 && mp <= 5000, "mono_phone={mp}");
        assert!(cp >= 13500 && cp <= 14500, "color_phone={cp}");
        assert!(mu >= 12400 && mu <= 13200, "mono_ultra={mu}");
        assert!(cu >= 36500 && cu <= 39000, "color_ultra={cu}");
        // Mono mode must omit color calibration patches!
        assert!(mono_phone.color_patches.is_empty());
        assert!(!color_phone.color_patches.is_empty());
    }
}
