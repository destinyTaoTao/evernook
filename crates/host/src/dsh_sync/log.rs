//! A dsh file is either JSONL or a sequence of independent zstd frames.
//! Never process a partial line, partial frame or an unverified checksum.
use evernook_storage::{Result, external};
use ruzstd::decoding::{BlockDecodingStrategy, FrameDecoder};
use same_file::Handle;
use std::{
    fs::File,
    io::{self, BufRead, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

const LIMIT: usize = 16 * 1024 * 1024;
const LARGE: &str = "dsh_batch_too_large";
const INCOMPLETE: &str = "dsh_log_incomplete";
const INVALID: &str = "invalid_dsh_log";

pub(super) struct Log {
    input: BufReader<Tail>,
    compressed: bool,
    initial: u64,
}

struct Tail {
    handle: Handle,
    path: PathBuf,
    offset: u64,
    follow: bool,
    stopped: Arc<AtomicBool>,
    eof: bool,
    replaced: bool,
}

impl Read for Tail {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            if self.stopped.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let n = self.handle.as_file_mut().read(buf)?;
            if n != 0 || buf.is_empty() {
                self.offset += n as u64;
                return Ok(n);
            }
            if !self.follow {
                self.eof = true;
                return Ok(0);
            }
            // Keep the opened file, never silently switch to a new session.
            if !self
                .path
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() >= self.offset)
                || !Handle::from_path(&self.path).is_ok_and(|current| current == self.handle)
            {
                self.replaced = true;
                return Err(io::ErrorKind::InvalidData.into());
            }
            thread::park_timeout(Duration::from_millis(500));
        }
    }
}

impl Log {
    pub(super) fn open(path: &Path, follow: bool, stopped: Arc<AtomicBool>) -> Result<Self> {
        let path = external(&std::path::absolute(path)?)?;
        if !path.metadata()?.is_file() {
            return Err(INVALID.into());
        }
        let file = File::open(&path)?;
        let initial = file.metadata()?.len();
        let compressed = path.extension().is_some_and(|ext| ext == "zstd");
        let tail = Tail {
            handle: Handle::from_file(file)?,
            path,
            offset: 0,
            follow,
            stopped,
            eof: false,
            replaced: false,
        };
        Ok(Self {
            input: BufReader::with_capacity(65536, tail),
            compressed,
            initial,
        })
    }

    pub(super) fn next(&mut self, batch: &mut Vec<u8>) -> Result<Option<bool>> {
        let result = self.read_batch(batch);
        if self.input.get_ref().replaced {
            return Err("dsh_log_replaced".into());
        }
        if self.input.get_ref().stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        result
    }

    fn read_batch(&mut self, batch: &mut Vec<u8>) -> Result<Option<bool>> {
        if self.input.fill_buf()?.is_empty() {
            return Ok(None);
        }
        // File position includes read-ahead. A record that straddles the boundary
        // is historical even when its suffix arrives after following began.
        let start = self.input.get_ref().offset - self.input.buffer().len() as u64;
        batch.clear();
        if self.compressed {
            read_frame(&mut self.input, batch)?;
        } else {
            self.input
                .by_ref()
                .take(LIMIT as u64 + 2)
                .read_until(b'\n', batch)?;
            if batch.strip_suffix(b"\n").unwrap_or(batch).len() > LIMIT {
                return Err(LARGE.into());
            }
            if !batch.ends_with(b"\n") {
                return Err(INCOMPLETE.into());
            }
        }
        batch.pop();
        Ok(Some(start >= self.initial))
    }
}

fn read_frame(input: &mut BufReader<Tail>, batch: &mut Vec<u8>) -> Result<()> {
    let failure = |tail: &Tail| if tail.eof { INCOMPLETE } else { INVALID };
    let mut frame = FrameDecoder::new();
    frame.set_max_window_size(LIMIT as u64);
    frame
        .init(&mut *input)
        .map_err(|_| failure(input.get_ref()))?;
    let expected = frame.content_size();
    if expected > LIMIT as u64 {
        return Err(LARGE.into());
    }
    while !frame.is_finished() {
        frame
            .decode_blocks(&mut *input, BlockDecodingStrategy::UptoBlocks(1))
            .map_err(|_| failure(input.get_ref()))?;
        if frame.can_collect() + batch.len() > LIMIT {
            return Err(LARGE.into());
        }
        frame.collect_to_writer(&mut *batch)?;
    }
    if (expected != 0 && expected != batch.len() as u64)
        || (frame.get_checksum_from_data().is_some()
            && frame.get_checksum_from_data() != frame.get_calculated_checksum())
    {
        return Err(INVALID.into());
    }
    if !batch.ends_with(b"\n") {
        return Err("invalid_dsh_batch".into());
    }
    Ok(())
}
