use serde::{Deserialize, Serialize};
use std::fmt;

/// The 2x2 capability matrix operating modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum OperatingMode {
    MonoStatic,
    ColorStatic,
    MonoAnimated,
    ColorAnimated,
}

impl OperatingMode {
    pub fn from_flags(color: bool, animation: bool) -> Self {
        match (color, animation) {
            (false, false) => Self::MonoStatic,
            (true, false) => Self::ColorStatic,
            (false, true) => Self::MonoAnimated,
            (true, true) => Self::ColorAnimated,
        }
    }

    pub fn is_color(self) -> bool {
        matches!(self, Self::ColorStatic | Self::ColorAnimated)
    }

    pub fn is_animated(self) -> bool {
        matches!(self, Self::MonoAnimated | Self::ColorAnimated)
    }

    pub fn bits_per_cell(self) -> usize {
        if self.is_color() { 3 } else { 1 }
    }
}

impl fmt::Display for OperatingMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MonoStatic => write!(f, "MONO_STATIC"),
            Self::ColorStatic => write!(f, "COLOR_STATIC"),
            Self::MonoAnimated => write!(f, "MONO_ANIMATED"),
            Self::ColorAnimated => write!(f, "COLOR_ANIMATED"),
        }
    }
}

/// Physical scanning profile constraining maximum static grid dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhysicalProfile {
    Phone,
    Ultra,
}

impl PhysicalProfile {
    pub fn max_static_grid_size(self) -> u16 {
        match self {
            Self::Phone => 220,
            Self::Ultra => 360,
        }
    }
}

impl fmt::Display for PhysicalProfile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Phone => write!(f, "phone"),
            Self::Ultra => write!(f, "ultra"),
        }
    }
}

/// Reed-Solomon error correction strength over GF(2^8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EccLevel {
    /// RS(255, 223): ~14.3% overhead, recommended default for ANIMATED modes.
    Low,
    /// RS(255, 205): ~24.4% overhead, recommended default for STATIC modes.
    Medium,
    /// RS(255, 175): ~45.7% overhead, for harsh optical or print conditions.
    High,
}

impl EccLevel {
    pub fn data_bytes(self) -> usize {
        match self {
            Self::Low => 223,
            Self::Medium => 205,
            Self::High => 175,
        }
    }

    pub fn parity_bytes(self) -> usize {
        255 - self.data_bytes()
    }

    pub fn to_bits(self) -> u8 {
        match self {
            Self::Low => 0,
            Self::Medium => 1,
            Self::High => 2,
        }
    }

    pub fn from_bits(bits: u8) -> Option<Self> {
        match bits & 0x03 {
            0 => Some(Self::Low),
            1 => Some(Self::Medium),
            2 => Some(Self::High),
            _ => None,
        }
    }

    pub fn default_for_mode(is_animated: bool) -> Self {
        if is_animated {
            Self::Low
        } else {
            Self::Medium
        }
    }
}

impl fmt::Display for EccLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Low => write!(f, "low"),
            Self::Medium => write!(f, "medium"),
            Self::High => write!(f, "high"),
        }
    }
}

/// Input payload serialization kind recorded in the frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PayloadKind {
    RawBytes,
    StructuredJson,
}

/// Number of distinct colors in the optical palette (2, 3, 4, 5, 6, or 8 colors).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PaletteMode {
    /// 2 colors (Black, White): 1.00 bit/cell.
    Colors2,
    /// 3 high-contrast ternary colors (default Black, Crimson Red, White): 1.50 bits/cell (2 cells = 3 bits).
    Colors3,
    /// 4 high-contrast CIELAB-maximin colors (Black, Indigo, Neon Green, White): 2.00 bits/cell.
    Colors4,
    /// 5 pure RGB + B/W colors (Black, White, Red, Green, Blue): 2.25 bits/cell (4 cells = 9 bits).
    Colors5,
    /// 6 high-separation optical colors: 2.50 bits/cell (4 cells = 10 bits).
    Colors6,
    /// 8 JAB Code ISO/IEC 23634 RGB cube colors: 3.00 bits/cell.
    Colors8,
}

impl PaletteMode {
    pub fn color_count(self) -> usize {
        match self {
            Self::Colors2 => 2,
            Self::Colors3 => 3,
            Self::Colors4 => 4,
            Self::Colors5 => 5,
            Self::Colors6 => 6,
            Self::Colors8 => 8,
        }
    }

    pub fn from_count(count: u8) -> Option<Self> {
        match count {
            2 => Some(Self::Colors2),
            3 => Some(Self::Colors3),
            4 => Some(Self::Colors4),
            5 => Some(Self::Colors5),
            6 => Some(Self::Colors6),
            8 => Some(Self::Colors8),
            _ => None,
        }
    }

    pub fn is_color(self) -> bool {
        !matches!(self, Self::Colors2)
    }

    pub fn to_bits(self) -> u8 {
        match self {
            Self::Colors2 => 0,
            Self::Colors3 => 4,
            Self::Colors4 => 1,
            Self::Colors5 => 5,
            Self::Colors6 => 2,
            Self::Colors8 => 3,
        }
    }

    pub fn from_bits(bits: u8) -> Self {
        match bits & 0x03 {
            0 => Self::Colors2,
            1 => Self::Colors4,
            2 => Self::Colors6,
            _ => Self::Colors8,
        }
    }

    /// Net data bits carried by `num_cells` data cells under this palette.
    pub fn bits_for_cells(self, num_cells: usize) -> usize {
        match self {
            Self::Colors2 => num_cells,
            // 2 cells of base-3 hold 3^2 = 9 >= 8 = 2^3 -> exact 3 bits per 2 cells (1.50 bits/cell).
            Self::Colors3 => (num_cells / 2) * 3,
            Self::Colors4 => num_cells * 2,
            // 4 cells of base-5 hold 5^4 = 625 >= 512 = 2^9 -> exact 9 bits per 4 cells (2.25 bits/cell).
            Self::Colors5 => (num_cells / 4) * 9,
            // 4 cells of base-6 hold 6^4 = 1296 >= 1024 = 2^10 -> exact 10 bits per 4 cells (2.50 bits/cell).
            Self::Colors6 => (num_cells / 4) * 10,
            Self::Colors8 => num_cells * 3,
        }
    }
}

impl fmt::Display for PaletteMode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}c", self.color_count())
    }
}

/// Frame aspect ratio geometry (Square 1:1, Landscape 16:9, or Portrait 9:16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AspectRatio {
    /// 1:1 square grid (`N x N`).
    #[default]
    Square,
    /// 16:9 wide horizontal grid (`W = round4(N * 16/9), H = N`), ideal for laptops/monitors.
    Landscape,
    /// 9:16 tall vertical grid (`W = N, H = round4(N * 16/9)`), ideal for phone screens.
    Portrait,
}

impl AspectRatio {
    /// Compute `(grid_w, grid_h)` from the nominal minor dimension `n`.
    pub fn dimensions(self, n: u16) -> (u16, u16) {
        let round4 = |v: f64| -> u16 { (((v / 4.0).round() as u16) * 4).max(48) };
        match self {
            Self::Square => (n, n),
            Self::Landscape => (round4(n as f64 * 16.0 / 9.0), n),
            Self::Portrait => (n, round4(n as f64 * 16.0 / 9.0)),
        }
    }

    pub fn magic_version(self) -> u8 {
        match self {
            Self::Square => 0x0A,
            Self::Landscape => 0x0B,
            Self::Portrait => 0x0C,
        }
    }

    pub fn from_magic_version(v: u8) -> Option<Self> {
        match v {
            0x0A => Some(Self::Square),
            0x0B => Some(Self::Landscape),
            0x0C => Some(Self::Portrait),
            _ => None,
        }
    }
}

impl fmt::Display for AspectRatio {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Square => write!(f, "square"),
            Self::Landscape => write!(f, "landscape"),
            Self::Portrait => write!(f, "portrait"),
        }
    }
}

/// Modulation engine: Spatial Grid, Dark Anti-Bloom Grid, or TriSquare (5 Shapes x 2/3/4/6/8 Colors + Anti-Bloom).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ModulationKind {
    #[default]
    Spatial,
    SpatialDark,
    TriSquare,
}

impl fmt::Display for ModulationKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Spatial => write!(f, "spatial"),
            Self::SpatialDark => write!(f, "spatialdark"),
            Self::TriSquare => write!(f, "trisquare"),
        }
    }
}

/// Configuration for encoding a payload into static or animated 2D optical codes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EncodeConfig {
    pub color: bool,
    /// Optional explicit palette size (2, 3, 4, 6, or 8). When None, derives from `color` (false -> 2, true -> 8).
    #[serde(default)]
    pub palette: Option<PaletteMode>,
    /// Optional user-selected RGB colors overriding the default nominal palette.
    /// Length must be at least `effective_palette().color_count()`. The decoder reads these
    /// colors automatically from the frame's dynamic Bottom Reference Bar and local patches.
    #[serde(default)]
    pub custom_palette: Option<Vec<[u8; 3]>>,
    /// Frame aspect ratio: Square (1:1), Landscape (16:9), or Portrait (9:16).
    #[serde(default)]
    pub aspect: AspectRatio,
    /// Modulation engine: Spatial Grid (default) or 2D-OFDM.
    #[serde(default)]
    pub modulation: ModulationKind,
    pub animation: bool,
    pub profile: PhysicalProfile,
    /// If None, defaults to `EccLevel::Medium` for static and `EccLevel::Low` for animated.
    pub ecc: Option<EccLevel>,
    /// If true, automatically upgrades MONO_STATIC -> COLOR_STATIC -> animated when capacity is exceeded.
    pub auto_upgrade: bool,
    pub payload_kind: PayloadKind,
    /// Zstandard compression level (recommended 19..=22).
    pub compression_level: i32,
    /// Optional pre-trained Zstandard shared dictionary.
    pub dictionary: Option<Vec<u8>>,
    /// Grid dimension for animated frames (multiple of 4 in 48..=220, default 108).
    pub animated_grid_size: u16,
    /// Recommended playback frame rate for animated output.
    pub fps: u8,
    /// Pixel size of each module cell when rendering images.
    pub cell_px: u32,
}

impl Default for EncodeConfig {
    fn default() -> Self {
        Self {
            color: true,
            palette: None,
            custom_palette: None,
            aspect: AspectRatio::Square,
            modulation: ModulationKind::Spatial,
            animation: false,
            profile: PhysicalProfile::Phone,
            ecc: None,
            auto_upgrade: false,
            payload_kind: PayloadKind::RawBytes,
            compression_level: 19,
            dictionary: None,
            animated_grid_size: 108,
            fps: 10,
            cell_px: 6,
        }
    }
}

impl EncodeConfig {
    pub fn effective_palette(&self) -> PaletteMode {
        match self.palette {
            Some(p) => p,
            None => {
                if self.color {
                    PaletteMode::Colors8
                } else {
                    PaletteMode::Colors2
                }
            }
        }
    }

    pub fn mode(&self) -> OperatingMode {
        OperatingMode::from_flags(self.effective_palette().is_color(), self.animation)
    }

    pub fn effective_ecc(&self) -> EccLevel {
        self.ecc
            .unwrap_or_else(|| EccLevel::default_for_mode(self.animation))
    }

    pub fn effective_animated_grid(&self) -> u16 {
        let clamped = self.animated_grid_size.clamp(48, 220);
        (clamped / 4) * 4
    }
}

/// Typed application envelope used by the web app and CLI for rich media transfer
/// (Text | Image | Video | Audio | File).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Text,
    Image,
    Video,
    Audio,
    File,
}

mod cbor_bytes {
    use serde::{de, Deserializer, Serializer};
    use std::fmt;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(bytes)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesOrSeqVisitor;
        impl<'de> de::Visitor<'de> for BytesOrSeqVisitor {
            type Value = Vec<u8>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a CBOR byte string or byte array")
            }
            fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                Ok(v.to_vec())
            }
            fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                Ok(v)
            }
            fn visit_seq<A: de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(b) = seq.next_element::<u8>()? {
                    out.push(b);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_any(BytesOrSeqVisitor)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MediaEnvelope {
    pub media_type: MediaType,
    pub filename: Option<String>,
    pub mime_type: String,
    #[serde(with = "cbor_bytes")]
    pub payload: Vec<u8>,
}
