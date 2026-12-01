//! Shared leaf types for Tine: ids, paths, state enums and the step plan.
//! No I/O beyond path computation lives here.

pub mod home;
pub mod ids;
pub mod plan;
pub mod states;

pub use home::TineHome;
pub use ids::{new_id, ForkName, NameError};

/// Current wall-clock time in unix milliseconds.
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Hex sha256 of bytes.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}
