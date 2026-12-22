use anyhow::{Context, Result, bail};
use memmap2::{Mmap, MmapOptions};
use std::fs::File;
use std::io::{self, Read, Seek};
use std::path::Path;
use tempfile::tempfile;

/// Keep this many streamed bytes in memory before spilling to disk.
const STREAM_MEMORY_LIMIT: usize = 4 * 1024 * 1024;

/// Files up to this size are read rather than mapped: it is no slower, and a
/// private copy cannot change or vanish while it is being searched.
const MAP_THRESHOLD: u64 = 1024 * 1024;

/// Size of each read from a stream.
const READ_CHUNK: usize = 65536;

/// One complete, read-only input.
pub enum MmapSource {
    Mapped(Mmap),
    Buffered(Vec<u8>),
}

impl MmapSource {
    /// Open a named input. Regular files are mapped; pipes, devices, and files
    /// that report no size (such as `/proc` entries) are read to the end.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        let path = path.as_ref();
        let result = (|| {
            let file = File::open(path)?;
            Self::from_file(file)
        })();
        result.with_context(|| format!("failed to open '{}'", path.display()))
    }

    /// Read standard input, mapping it directly when it is a redirected file.
    pub fn from_stdin() -> Result<Self> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;
            if let Ok(fd) = io::stdin().as_fd().try_clone_to_owned() {
                let mut file = File::from(fd);
                // A partly consumed descriptor must be read from its current
                // offset, so only map one that is still at the beginning.
                let at_start = file.stream_position().is_ok_and(|p| p == 0);
                if at_start && file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
                    if let Ok(source) = Self::map(&file) {
                        // The offset is shared with the shell: leave it where
                        // reading would have, so nobody sees the input twice.
                        file.seek(io::SeekFrom::End(0))?;
                        return Ok(source);
                    }
                }
            }
        }
        Self::from_stream(io::stdin().lock()).context("cannot read standard input")
    }

    pub fn from_file(mut file: File) -> Result<Self> {
        let metadata = file.metadata()?;
        if metadata.is_dir() {
            bail!("is a directory");
        }
        if metadata.is_file() && metadata.len() > 0 {
            if metadata.len() <= MAP_THRESHOLD {
                let mut buffer = Vec::with_capacity(metadata.len() as usize + 1);
                file.read_to_end(&mut buffer)?;
                return Ok(Self::Buffered(buffer));
            }
            if let Ok(source) = Self::map(&file) {
                return Ok(source);
            }
        }
        Self::from_stream(file)
    }

    fn from_stream(mut stream: impl Read) -> Result<Self> {
        let mut buffer = Vec::new();
        stream
            .by_ref()
            .take(STREAM_MEMORY_LIMIT as u64 + 1)
            .read_to_end(&mut buffer)?;
        if buffer.len() <= STREAM_MEMORY_LIMIT {
            return Ok(Self::Buffered(buffer));
        }

        let mut spill = tempfile().context("cannot create a spill file")?;
        io::Write::write_all(&mut spill, &buffer).context("cannot write the spill file")?;
        drop(buffer);
        let mut chunk = vec![0u8; READ_CHUNK];
        loop {
            let n = match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            io::Write::write_all(&mut spill, &chunk[..n]).context("cannot write the spill file")?;
        }
        Self::map(&spill)
    }

    fn map(file: &File) -> Result<Self> {
        usize::try_from(file.metadata()?.len()).context("file is too large to map")?;
        // SAFETY: the mapping is private and read-only. As with every mapped
        // reader, another process truncating the file during the run can raise
        // SIGBUS, which `main` turns into an error message; se never truncates
        // its own inputs (`-i` renames).
        let mmap = unsafe { MmapOptions::new().map(file)? };
        #[cfg(unix)]
        {
            use memmap2::Advice;
            // Hints only: failure changes nothing but speed.
            let _ = mmap.advise(Advice::Sequential);
            let _ = mmap.advise(Advice::WillNeed);
        }
        Ok(Self::Mapped(mmap))
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Mapped(mmap) => mmap,
            Self::Buffered(bytes) => bytes,
        }
    }
}
