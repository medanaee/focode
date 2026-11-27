pub mod compression;
pub mod config;
pub mod ecc;
pub mod error;
pub mod fountain;
pub mod layout;
pub mod packing;
pub mod pipeline;
pub mod render;
pub mod stress_test;
pub mod trisquare;
pub mod vision;

pub use config::{
    AspectRatio, EccLevel, EncodeConfig, MediaEnvelope, MediaType, ModulationKind, OperatingMode,
    PaletteMode, PayloadKind, PhysicalProfile,
};
pub use error::{FocodeError, Result};
pub use pipeline::{
    encode_static, encode_stream, estimate_capacity, AnimatedStreamEncoder, CapacityEstimate,
    StaticEncodeResult,
};
pub use vision::{
    decode_single_frame, FrameDecodeMetrics, SessionProgress, StaticDecodeResult,
    StreamDecoderSession,
};
