//! SMPTE source timecode is distinct from the container's presentation start timestamp.
use super::ExportError;
use crate::time::{FrameRate, Time};

pub fn parse(text: Option<&str>, rate: FrameRate) -> Result<Time, ExportError> {
    let Some(text) = text else {
        return Ok(Time::ZERO);
    };
    let bytes = text.as_bytes();
    if bytes.len() != 11 || bytes[2] != b':' || bytes[5] != b':' || !b":;".contains(&bytes[8]) {
        return Err(ExportError::InvalidMetadata);
    }
    let mut parts = [0_i64; 4];
    for (i, start) in [0, 3, 6, 9].iter().enumerate() {
        let pair = &bytes[*start..*start + 2];
        if !pair.iter().all(u8::is_ascii_digit) {
            return Err(ExportError::InvalidMetadata);
        }
        parts[i] = i64::from(pair[0] - b'0') * 10 + i64::from(pair[1] - b'0');
    }
    let [h, m, s, f] = parts;
    let nominal = (i64::from(rate.numerator()) + i64::from(rate.denominator()) / 2)
        / i64::from(rate.denominator());
    if h > 23 || m > 59 || s > 59 || nominal == 0 || f >= nominal {
        return Err(ExportError::InvalidMetadata);
    }
    let mut frames = ((h * 60 + m) * 60 + s) * nominal + f;
    if bytes[8] == b';' {
        let n = u64::from(rate.numerator());
        let d = u64::from(rate.denominator());
        let drop = if n * 1001 == d * 30000 {
            2
        } else if n * 1001 == d * 60000 {
            4
        } else {
            return Err(ExportError::InvalidMetadata);
        };
        if m % 10 != 0 && s == 0 && f < drop {
            return Err(ExportError::InvalidMetadata);
        }
        let minutes = h * 60 + m;
        frames -= drop * (minutes - minutes / 10);
    }
    frames
        .checked_mul(rate.frame_duration().0)
        .map(Time)
        .ok_or(ExportError::InvalidMetadata)
}
