//! Bounded metadata reader for our mono signed-16-bit PCM RIFF/RF64 cache files.
use crate::time::{FLICKS_PER_SECOND, Time};
use std::{
    fs::File,
    io::{self, BufReader, Read, Seek, SeekFrom},
    path::Path,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmInfo {
    pub sample_rate: u32,
    pub samples: u64,
    pub data_offset: u64,
}
impl PcmInfo {
    pub fn duration(self) -> Time {
        Time(
            (i128::from(self.samples) * i128::from(FLICKS_PER_SECOND)
                / i128::from(self.sample_rate)) as i64,
        )
    }
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid cached PCM audio")
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes(b.try_into().unwrap())
}
fn u64le(b: &[u8]) -> u64 {
    u64::from_le_bytes(b.try_into().unwrap())
}

pub fn inspect(path: &Path) -> io::Result<PcmInfo> {
    let mut file = File::open(path)?;
    inspect_file(&mut file)
}

fn inspect_file(file: &mut File) -> io::Result<PcmInfo> {
    let length = file.metadata()?.len();
    let mut header = [0; 12];
    file.read_exact(&mut header)?;
    let rf64 = &header[..4] == b"RF64";
    if (!rf64 && &header[..4] != b"RIFF") || &header[8..] != b"WAVE" {
        return Err(invalid());
    }
    let mut end = if rf64 {
        length
    } else {
        u64::from(u32le(&header[4..8])) + 8
    };
    if end != length {
        return Err(invalid());
    }
    let mut data_size = None;
    let mut format = None;
    let mut data = None;
    // Skip unknown chunks without allocating their contents. A malformed cache
    // cannot force unbounded memory, arithmetic wraparound or a long scan.
    for _ in 0..4096 {
        let position = file.stream_position()?;
        if position == end {
            break;
        }
        if position.checked_add(8).is_none_or(|v| v > end) {
            return Err(invalid());
        }
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        let mut size = u64::from(u32le(&chunk[4..]));
        let offset = position + 8;
        if &chunk[..4] == b"data" && rf64 && size == u64::from(u32::MAX) {
            size = data_size.ok_or_else(invalid)?;
        }
        let next = offset
            .checked_add(size)
            .and_then(|v| v.checked_add(size % 2))
            .ok_or_else(invalid)?;
        if next > end {
            return Err(invalid());
        }
        match &chunk[..4] {
            b"ds64" if rf64 => {
                if data_size.is_some() || size < 28 {
                    return Err(invalid());
                }
                let mut values = [0; 28];
                file.read_exact(&mut values)?;
                end = u64le(&values[..8]).checked_add(8).ok_or_else(invalid)?;
                if end != length {
                    return Err(invalid());
                }
                data_size = Some(u64le(&values[8..16]));
            }
            b"fmt " => {
                if format.is_some() || size < 16 {
                    return Err(invalid());
                }
                let mut values = [0; 16];
                file.read_exact(&mut values)?;
                let rate = u32le(&values[4..8]);
                if values[..4] != [1, 0, 1, 0]
                    || values[12..] != [2, 0, 16, 0]
                    || !(8000..=192000).contains(&rate)
                    || u32le(&values[8..12]) != rate * 2
                {
                    return Err(invalid());
                }
                format = Some(rate);
            }
            b"data" => {
                if data.is_some() || size == 0 || size % 2 != 0 {
                    return Err(invalid());
                }
                data = Some((offset, size / 2));
            }
            _ => {}
        }
        file.seek(SeekFrom::Start(next))?;
    }
    if file.stream_position()? != end || (rf64 && data_size.is_none()) {
        return Err(invalid());
    }
    let (data_offset, samples) = data.ok_or_else(invalid)?;
    let sample_rate = format.ok_or_else(invalid)?;
    if i128::from(samples) * i128::from(FLICKS_PER_SECOND) / i128::from(sample_rate)
        > i128::from(i64::MAX)
    {
        return Err(invalid());
    }
    Ok(PcmInfo {
        sample_rate,
        samples,
        data_offset,
    })
}

/// Validated, bounded sample reader. Metadata and samples come from the same
/// open file; no whole-recording allocation and no reads past the data chunk.
pub struct PcmReader {
    reader: BufReader<File>,
    pub info: PcmInfo,
    remaining: u64,
}
impl PcmReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = File::open(path)?;
        let info = inspect_file(&mut file)?;
        file.seek(SeekFrom::Start(info.data_offset))?;
        Ok(Self {
            reader: BufReader::with_capacity(64 * 1024, file),
            info,
            remaining: info.samples,
        })
    }

    pub fn seek_sample(&mut self, sample: u64) -> io::Result<()> {
        if sample > self.info.samples {
            return Err(invalid());
        }
        self.reader
            .seek(SeekFrom::Start(self.info.data_offset + sample * 2))?;
        self.remaining = self.info.samples - sample;
        Ok(())
    }

    pub fn read_samples(&mut self, output: &mut [i16]) -> io::Result<usize> {
        let count = output
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        let mut bytes = [0u8; 8192];
        for chunk in output[..count].chunks_mut(bytes.len() / 2) {
            self.reader.read_exact(&mut bytes[..chunk.len() * 2])?;
            for (sample, pair) in chunk.iter_mut().zip(bytes.as_chunks::<2>().0) {
                *sample = i16::from_le_bytes([pair[0], pair[1]]);
            }
        }
        self.remaining -= count as u64;
        Ok(count)
    }
}
