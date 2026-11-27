use crate::config::OperatingMode;
use thiserror::Error;

/// Unified error type for all focode encoding, decoding, and vision operations.
#[derive(Debug, Error)]
pub enum FocodeError {
    #[error(
        "payload exceeds static capacity: {actual_bytes} bytes > max {max_bytes} bytes (suggested mode: {suggested_mode})"
    )]
    PayloadExceedsStaticCapacity {
        actual_bytes: usize,
        max_bytes: usize,
        suggested_mode: OperatingMode,
    },

    #[error("packing error: {0}")]
    Packing(String),

    #[error("compression error: {0}")]
    Compression(String),

    #[error("reed-solomon ecc error: {0}")]
    Ecc(String),

    #[error("fountain code error: {0}")]
    Fountain(String),

    #[error("layout error: {0}")]
    Layout(String),

    #[error("vision decode error: {0}")]
    Vision(String),

    #[error("global integrity checksum mismatch: expected 0x{expected:08x}, got 0x{actual:08x}")]
    ChecksumMismatch { expected: u32, actual: u32 },

    #[error("frame CRC-16 mismatch: expected 0x{expected:04x}, got 0x{actual:04x}")]
    FrameCrcMismatch { expected: u16, actual: u16 },

    #[error("invalid frame header: {0}")]
    InvalidHeader(String),

    #[error("io error: {0}")]
    Io(String),
}

pub type Result<T> = std::result::Result<T, FocodeError>;
