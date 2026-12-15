pub mod mkv;
pub mod mp4;

use crate::probe::MediaInfo;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::Instant;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum ContainerError {
    #[error("I/O error while reading container: {0}")]
    Io(#[from] std::io::Error),
    #[error("malformed container structure: {0}")]
    Malformed(String),
}

/// Attempts an instant pure-Rust parse for MP4/MOV or MKV/WebM containers.
/// Returns `Ok(None)` when the format is unsupported or lacks an index (e.g., fragmented MP4
/// or MKV missing `Cues`) so the caller cleanly falls back to `ffprobe`.
pub fn probe_fast(path: &Path) -> Result<Option<MediaInfo>, ContainerError> {
    let started = Instant::now();
    let file = File::open(path)?;
    let file_size = file.metadata()?.len();
    let mut reader = BufReader::new(file);

    let mut magic = [0u8; 12];
    let mut n = 0usize;
    while n < magic.len() {
        let read = reader.read(&mut magic[n..])?;
        if read == 0 {
            break;
        }
        n += read;
    }
    reader.seek(SeekFrom::Start(0))?;

    let is_mp4_like = n >= 8
        && matches!(
            &magic[4..8],
            b"ftyp" | b"moov" | b"mdat" | b"free" | b"wide" | b"skip"
        );
    let mut info = if is_mp4_like {
        mp4::parse_mp4(&mut reader, path, file_size)?
    } else if n >= 4 && magic[0..4] == [0x1A, 0x45, 0xDF, 0xA3] {
        mkv::parse_mkv(&mut reader, path, file_size)?
    } else {
        None
    };

    if let Some(ref mut media) = info {
        media.probe_elapsed_us = started.elapsed().as_micros() as u64;
    }
    Ok(info)
}
