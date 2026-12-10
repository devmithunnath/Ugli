//! 100 Hz signed PCM min/max and RMS envelopes, cached in the versioned RCPK format.
use super::{extract::Cancellation, wav::PcmReader};
use crate::time::{FLICKS_PER_SECOND, TimeRange};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::Path,
};

const RATE: u64 = 100;
const MAX_COUNT: usize = 24 * 3600 * RATE as usize;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
pub struct PeakPair {
    pub min: i16,
    pub max: i16,
}
#[derive(Clone, Debug)]
pub struct Peaks {
    pairs: Vec<PeakPair>,
    rms: Vec<f32>,
    duration: i64,
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid waveform cache")
}
fn cancelled(cancel: &Cancellation) -> io::Result<()> {
    if cancel.is_cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Waveform preparation cancelled",
        ))
    } else {
        Ok(())
    }
}
impl Peaks {
    pub fn load_or_generate(audio: &Path, cache: &Path, cancel: &Cancellation) -> io::Result<Self> {
        cancelled(cancel)?;
        let mut reader = PcmReader::open(audio)?;
        let info = reader.info;
        let count = usize::try_from(
            (u128::from(info.samples) * u128::from(RATE)).div_ceil(u128::from(info.sample_rate)),
        )
        .map_err(|_| invalid())?;
        if count == 0 || count > MAX_COUNT {
            return Err(invalid());
        }
        // Reject links; generated data must never overwrite an unrelated file.
        if fs::symlink_metadata(cache).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(invalid());
        }
        if let Ok(value) = Self::read(cache, count, info.duration().0) {
            return Ok(value);
        }
        let mut pairs = Vec::with_capacity(count);
        let mut rms = Vec::with_capacity(count);
        let mut samples = vec![0; u64::from(info.sample_rate).div_ceil(RATE) as usize];
        let mut cursor = 0;
        for index in 0..count {
            cancelled(cancel)?;
            let end = (((index as u128 + 1) * u128::from(info.sample_rate) / u128::from(RATE))
                as u64)
                .min(info.samples);
            let frames = (end - cursor) as usize;
            if reader.read_samples(&mut samples[..frames])? != frames || frames == 0 {
                return Err(invalid());
            }
            pairs.push(PeakPair {
                min: *samples[..frames].iter().min().unwrap(),
                max: *samples[..frames].iter().max().unwrap(),
            });
            let mean_square = samples[..frames]
                .iter()
                .map(|s| f64::from(*s).powi(2))
                .sum::<f64>()
                / frames as f64;
            rms.push((mean_square.sqrt() / 32768.0) as f32);
            cursor = end;
        }
        let result = Self {
            pairs,
            rms,
            duration: info.duration().0,
        };
        let temporary = cache.with_extension(format!("{}.tmp", uuid::Uuid::now_v7()));
        let write = (|| {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)?;
            file.write_all(b"RCPK")?;
            file.write_all(&2u16.to_le_bytes())?;
            file.write_all(&(RATE as u16).to_le_bytes())?;
            file.write_all(&(count as u64).to_le_bytes())?;
            let mut file = io::BufWriter::new(file);
            for (pair, rms) in result.pairs.iter().zip(&result.rms) {
                file.write_all(&pair.min.to_le_bytes())?;
                file.write_all(&pair.max.to_le_bytes())?;
                file.write_all(&rms.to_le_bytes())?;
            }
            file.flush()?;
            cancelled(cancel)?;
            fs::rename(&temporary, cache)
        })();
        if write.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        write?;
        Ok(result)
    }
    /// Constructs peaks directly from validated 100 Hz peak pairs and RMS amplitudes.
    pub fn from_raw(pairs: Vec<PeakPair>, rms: Vec<f32>, duration: i64) -> io::Result<Self> {
        if pairs.is_empty() || pairs.len() != rms.len() || pairs.len() > MAX_COUNT || duration <= 0
        {
            return Err(invalid());
        }
        for (pair, &amplitude) in pairs.iter().zip(&rms) {
            if pair.min > pair.max || !amplitude.is_finite() || !(0.0..=1.0).contains(&amplitude) {
                return Err(invalid());
            }
        }
        Ok(Self {
            pairs,
            rms,
            duration,
        })
    }

    pub fn duration_flicks(&self) -> i64 {
        self.duration
    }

    /// Reads a cached `RCPK` v2 waveform file directly without requiring the raw WAV.
    pub fn read_cached(path: &Path, duration: i64) -> io::Result<Self> {
        if fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink() || !m.is_file()) {
            return Err(invalid());
        }
        let mut file = File::open(path)?;
        let mut header = [0; 16];
        file.read_exact(&mut header)?;
        if &header[..4] != b"RCPK"
            || header[4..6] != 2u16.to_le_bytes()
            || header[6..8] != (RATE as u16).to_le_bytes()
        {
            return Err(invalid());
        }
        let count = usize::try_from(u64::from_le_bytes(header[8..16].try_into().unwrap()))
            .map_err(|_| invalid())?;
        if count == 0 || count > MAX_COUNT {
            return Err(invalid());
        }
        let resolved_duration = if duration > 0 {
            duration
        } else {
            count as i64 * (FLICKS_PER_SECOND / RATE as i64)
        };
        Self::read(path, count, resolved_duration)
    }

    fn read(path: &Path, count: usize, duration: i64) -> io::Result<Self> {
        let mut file = File::open(path)?;
        if file.metadata()?.len() != 16 + count as u64 * 8 {
            return Err(invalid());
        }
        let mut header = [0; 16];
        file.read_exact(&mut header)?;
        if &header[..4] != b"RCPK"
            || header[4..6] != 2u16.to_le_bytes()
            || header[6..8] != (RATE as u16).to_le_bytes()
            || header[8..] != (count as u64).to_le_bytes()
        {
            return Err(invalid());
        }
        let mut file = io::BufReader::new(file);
        let mut pairs = Vec::with_capacity(count);
        let mut rms = Vec::with_capacity(count);
        for _ in 0..count {
            let mut bytes = [0; 8];
            file.read_exact(&mut bytes)?;
            let pair = PeakPair {
                min: i16::from_le_bytes([bytes[0], bytes[1]]),
                max: i16::from_le_bytes([bytes[2], bytes[3]]),
            };
            if pair.min > pair.max {
                return Err(invalid());
            }
            let amplitude = f32::from_le_bytes(bytes[4..8].try_into().unwrap());
            if !amplitude.is_finite() || !(0.0..=1.0).contains(&amplitude) {
                return Err(invalid());
            }
            rms.push(amplitude);
            pairs.push(pair);
        }
        Ok(Self {
            pairs,
            rms,
            duration,
        })
    }
    /// Duration-weighted RMS at the cache's 10 ms resolution. Audio tails are silence.
    pub fn query_rms(&self, range: TimeRange, buckets: u32) -> io::Result<Vec<f32>> {
        if buckets == 0 || buckets > 16384 || range.end().0 > 24 * 3600 * FLICKS_PER_SECOND {
            return Err(invalid());
        }
        let step = FLICKS_PER_SECOND as f64 / RATE as f64;
        let mut output = Vec::with_capacity(buckets as usize);
        for bucket in 0..buckets {
            let start =
                range.start().0 as f64 + range.duration().0 as f64 * bucket as f64 / buckets as f64;
            let end = range.start().0 as f64
                + range.duration().0 as f64 * (bucket + 1) as f64 / buckets as f64;
            let mut energy = 0.0;
            let first = (start / step).floor() as usize;
            let last = ((end.min(self.duration as f64) / step).ceil() as usize).min(self.rms.len());
            for index in first..last {
                let overlap = (end.min((index + 1) as f64 * step).min(self.duration as f64)
                    - start.max(index as f64 * step))
                .max(0.0);
                energy += f64::from(self.rms[index]).powi(2) * overlap;
            }
            output.push((energy / (end - start)).sqrt() as f32);
        }
        Ok(output)
    }
    /// Display gain is fixed for the entire recording, independent of zoom/range.
    /// Preserve linear RMS ratios and true silence; never normalize individual bars.
    /// The 0.01 floor caps visual gain at 100x so near-silent noise stays small.
    /// This only scales the graph, never the source PCM or exported audio.
    pub fn query_display_rms(&self, range: TimeRange, buckets: u32) -> io::Result<Vec<f32>> {
        let reference = self.rms.iter().copied().fold(0.01_f32, f32::max);
        Ok(self
            .query_rms(range, buckets)?
            .into_iter()
            .map(|rms| (rms / reference).clamp(0.0, 1.0))
            .collect())
    }
    /// Exact output bucket count, conservative envelope at the 10 ms cache resolution.
    pub fn query(&self, range: TimeRange, buckets: u32) -> io::Result<Vec<PeakPair>> {
        if buckets == 0 || buckets > 16384 || range.end().0 > 24 * 3600 * FLICKS_PER_SECOND {
            return Err(invalid());
        }
        let mut output = Vec::with_capacity(buckets as usize);
        for bucket in 0..buckets {
            let from = i128::from(range.start().0)
                + i128::from(range.duration().0) * i128::from(bucket) / i128::from(buckets);
            let to = i128::from(range.start().0)
                + i128::from(range.duration().0) * i128::from(bucket + 1) / i128::from(buckets);
            // Video can outlast its audio track. Preserve the requested timeline
            // width and draw missing PCM as zero rather than stretching its tail.
            if from >= i128::from(self.duration) {
                output.push(PeakPair { min: 0, max: 0 });
                continue;
            }
            let beyond_audio = to > i128::from(self.duration);
            let to = to.min(i128::from(self.duration));
            let first = (from * i128::from(RATE) / i128::from(FLICKS_PER_SECOND)) as usize;
            let last = ((to * i128::from(RATE) + i128::from(FLICKS_PER_SECOND) - 1)
                / i128::from(FLICKS_PER_SECOND)) as usize;
            let slice = &self.pairs
                [first.min(self.pairs.len() - 1)..last.max(first + 1).min(self.pairs.len())];
            output.push(PeakPair {
                min: slice
                    .iter()
                    .map(|p| p.min)
                    .min()
                    .unwrap()
                    .min(if beyond_audio { 0 } else { i16::MAX }),
                max: slice
                    .iter()
                    .map(|p| p.max)
                    .max()
                    .unwrap()
                    .max(if beyond_audio { 0 } else { i16::MIN }),
            });
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::time::Time;
    #[test]
    fn quiet_audio_display_preserves_levels_silence_and_zoom_alignment() {
        // Quiet audio previously fell entirely under the UI's 5% height floor.
        // Independent 10 ms cache windows contain quiet/louder/silent sections.
        let peaks = Peaks {
            pairs: vec![
                PeakPair {
                    min: -1000,
                    max: 1000
                };
                400
            ],
            rms: [
                vec![0.004; 100],
                vec![0.02; 100],
                vec![0.0; 100],
                vec![0.01; 100],
            ]
            .concat(),
            duration: 4 * FLICKS_PER_SECOND,
        };
        let range = TimeRange::new(Time(0), Time(4 * FLICKS_PER_SECOND)).unwrap();
        let raw = peaks.query_rms(range, 4).unwrap();
        let display = peaks.query_display_rms(range, 4).unwrap();
        for (actual, expected) in display.iter().zip([0.2, 1.0, 0.0, 0.5]) {
            assert!((actual - expected).abs() < 0.00001);
        }
        assert_eq!(raw[2], 0.0);
        assert!((raw[0] - 0.004).abs() < 0.00001);
        let zoomed = peaks.query_display_rms(range, 400).unwrap();
        for (index, amplitude) in zoomed.iter().enumerate() {
            assert!((amplitude - display[index / 100]).abs() < 0.00001);
        }
        // A cropped quiet range retains the same scale; zoom must not pump gain.
        let quiet = TimeRange::new(Time(0), Time(FLICKS_PER_SECOND)).unwrap();
        assert!((peaks.query_display_rms(quiet, 1).unwrap()[0] - 0.2).abs() < 0.00001);
        let tail =
            TimeRange::new(Time(4 * FLICKS_PER_SECOND), Time(5 * FLICKS_PER_SECOND)).unwrap();
        assert_eq!(peaks.query_display_rms(tail, 10).unwrap(), vec![0.0; 10]);
        let noise = Peaks {
            pairs: vec![PeakPair { min: -1, max: 1 }; 100],
            rms: vec![0.0001; 100],
            duration: FLICKS_PER_SECOND,
        };
        assert!(
            noise
                .query_display_rms(quiet, 10)
                .unwrap()
                .iter()
                .all(|v| *v <= 0.011)
        );
    }
    #[test]
    fn envelope_queries_cache_reuse_and_corruption_recovery() {
        let dir = std::env::temp_dir().join(format!("ugli-peaks-{}", uuid::Uuid::now_v7()));
        fs::create_dir(&dir).unwrap();
        let wav = dir.join("audio.wav");
        let cache = dir.join("peaks.bin");
        let samples: Vec<i16> = (0..16001)
            .map(|i| {
                if i < 8000 {
                    if i % 2 == 0 { -10000 } else { 20000 }
                } else {
                    0
                }
            })
            .collect();
        let bytes = (samples.len() * 2) as u32;
        let mut file = File::create(&wav).unwrap();
        file.write_all(b"RIFF").unwrap();
        file.write_all(&(36 + bytes).to_le_bytes()).unwrap();
        file.write_all(b"WAVEfmt ").unwrap();
        file.write_all(&16u32.to_le_bytes()).unwrap();
        file.write_all(&[1, 0, 1, 0]).unwrap();
        file.write_all(&16000u32.to_le_bytes()).unwrap();
        file.write_all(&32000u32.to_le_bytes()).unwrap();
        file.write_all(&[2, 0, 16, 0]).unwrap();
        file.write_all(b"data").unwrap();
        file.write_all(&bytes.to_le_bytes()).unwrap();
        for value in samples {
            file.write_all(&value.to_le_bytes()).unwrap();
        }
        drop(file);
        let cancel = Cancellation::default();
        let peaks = Peaks::load_or_generate(&wav, &cache, &cancel).unwrap();
        assert_eq!(peaks.pairs.len(), 101);
        let rms = peaks
            .query_rms(TimeRange::new(Time(0), Time(FLICKS_PER_SECOND)).unwrap(), 2)
            .unwrap();
        assert!((rms[0] - (250_000_000f32).sqrt() / 32768.0).abs() < 0.0001);
        assert_eq!(rms[1], 0.0);
        let range = TimeRange::new(Time(0), Time(FLICKS_PER_SECOND)).unwrap();
        let query = peaks.query(range, 2).unwrap();
        assert_eq!(
            query,
            vec![
                PeakPair {
                    min: -10000,
                    max: 20000
                },
                PeakPair { min: 0, max: 0 }
            ]
        );
        for count in [1, 99, 1200, 16384] {
            assert_eq!(peaks.query(range, count).unwrap().len(), count as usize);
        }
        assert!(peaks.query(range, 0).is_err());
        assert!(peaks.query(range, 16385).is_err());
        let tail = Peaks {
            pairs: vec![PeakPair { min: 100, max: 200 }; 100],
            rms: vec![0.005; 100],
            duration: FLICKS_PER_SECOND,
        };
        let extended = tail
            .query(
                TimeRange::new(Time(0), Time(2 * FLICKS_PER_SECOND)).unwrap(),
                4,
            )
            .unwrap();
        assert_eq!(
            extended,
            vec![
                PeakPair { min: 100, max: 200 },
                PeakPair { min: 100, max: 200 },
                PeakPair { min: 0, max: 0 },
                PeakPair { min: 0, max: 0 }
            ]
        );
        let across_tail = tail
            .query(
                TimeRange::new(Time(FLICKS_PER_SECOND / 2), Time(2 * FLICKS_PER_SECOND)).unwrap(),
                1,
            )
            .unwrap();
        assert_eq!(across_tail, vec![PeakPair { min: 0, max: 200 }]);
        let stamp = fs::metadata(&cache).unwrap().modified().unwrap();
        Peaks::load_or_generate(&wav, &cache, &cancel).unwrap();
        assert_eq!(stamp, fs::metadata(&cache).unwrap().modified().unwrap());
        fs::write(&cache, b"broken").unwrap();
        assert_eq!(
            Peaks::load_or_generate(&wav, &cache, &cancel)
                .unwrap()
                .query(range, 2)
                .unwrap(),
            query
        );
        cancel.cancel();
        assert!(Peaks::load_or_generate(&wav, &cache, &cancel).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
