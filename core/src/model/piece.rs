use super::{ModelError, SourceId};
use crate::time::{Time, TimeRange};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct PieceAddress {
    pub source_order: u32,
    pub index: u32,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum PieceStatus {
    Pending,
    Transcribing,
    Analyzing,
    Done,
    Failed { reason: String },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "PieceData")]
pub struct Piece {
    pub address: PieceAddress,
    pub source_id: SourceId,
    pub owned: TimeRange,
    pub padded: TimeRange,
    status: PieceStatus,
    pub attempts: u32,
}
#[derive(Deserialize)]
struct PieceData {
    address: PieceAddress,
    source_id: SourceId,
    owned: TimeRange,
    padded: TimeRange,
    status: PieceStatus,
    attempts: u32,
}
impl TryFrom<PieceData> for Piece {
    type Error = ModelError;
    fn try_from(data: PieceData) -> Result<Self, Self::Error> {
        if !data.padded.contains_range(data.owned) {
            return Err(ModelError::Invalid(
                "piece padding must contain owned range",
            ));
        }
        Ok(Self {
            address: data.address,
            source_id: data.source_id,
            owned: data.owned,
            padded: data.padded,
            status: data.status,
            attempts: data.attempts,
        })
    }
}

impl Piece {
    pub fn new(
        address: PieceAddress,
        source_id: SourceId,
        owned: TimeRange,
        padded: TimeRange,
        source_duration: Time,
    ) -> Result<Self, ModelError> {
        if !padded.contains_range(owned) || padded.end() > source_duration {
            return Err(ModelError::Invalid(
                "piece padding must contain owned range within one source",
            ));
        }
        Ok(Self {
            address,
            source_id,
            owned,
            padded,
            status: PieceStatus::Pending,
            attempts: 0,
        })
    }
    pub fn status(&self) -> &PieceStatus {
        &self.status
    }
    pub fn transition(&mut self, next: PieceStatus, ai_enabled: bool) -> Result<(), ModelError> {
        use PieceStatus::*;
        let valid = matches!(
            (&self.status, &next),
            (Pending, Transcribing)
                | (Transcribing, Analyzing)
                | (Analyzing, Done)
                | (Failed { .. }, Pending)
        ) || matches!(
            (&self.status, &next),
            (Pending | Transcribing | Analyzing, Failed { .. })
        ) || (!ai_enabled && matches!((&self.status, &next), (Transcribing, Done)));
        if !valid {
            return Err(ModelError::Invalid("invalid piece status transition"));
        }
        if next == Transcribing {
            self.attempts = self
                .attempts
                .checked_add(1)
                .ok_or(ModelError::Invalid("too many transcription attempts"))?;
        }
        self.status = next;
        Ok(())
    }
}
