use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

use crate::{common::progress_stop_handler::check_if_stop_received, tools::similar_videos::frames_hash::VideoHash};

const END_SIZE: u64 = 4096;
// Many files are read at once, and with small parts a hard drive spends too much time on moving between them
const READ_SIZE: u64 = 16 * 1024 * 1024;

// Almost all files with the same size that are not copies differ at one of the ends
pub(super) fn hash_ends(path: &Path) -> Result<VideoHash, String> {
    let read = || -> io::Result<(Vec<u8>, u64)> {
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        let mut data = Vec::new();
        (&file).take(END_SIZE).read_to_end(&mut data)?;
        file.seek(SeekFrom::Start(size.saturating_sub(END_SIZE)))?;
        file.take(END_SIZE).read_to_end(&mut data)?;
        Ok((data, size))
    };
    let (data, length) = read().map_err(|e| e.to_string())?;
    let hash = blake3::hash(&data).to_string();
    Ok(VideoHash { hash, length })
}

// None when stopped
pub(super) fn hash_whole_file(path: &Path, stop_flag: &Arc<AtomicBool>) -> Option<Result<VideoHash, String>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) => return Some(Err(e.to_string())),
    };
    let mut part = Vec::new();
    let mut hasher = blake3::Hasher::new();
    loop {
        if check_if_stop_received(stop_flag) {
            return None;
        }
        part.clear();
        match (&file).take(READ_SIZE).read_to_end(&mut part) {
            Ok(0) => {
                return Some(Ok(VideoHash {
                    hash: hasher.finalize().to_string(),
                    length: hasher.count(),
                }));
            }
            Ok(_) => hasher.update(&part),
            Err(e) => return Some(Err(e.to_string())),
        };
    }
}

#[cfg(test)]
mod tests;
