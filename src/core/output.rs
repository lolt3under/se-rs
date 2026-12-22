//! The single output stream shared by every printing command.
//!
//! All printers write through one buffer. That keeps output in execution order
//! (`p =` interleaves per view) and gives one place to notice a write failure,
//! so a full disk can never look like success.

use std::cell::{Cell, RefCell};
use std::io::{self, Write};

/// Append `n` in decimal. Used where formatting machinery would dominate.
pub fn push_decimal(mut n: u64, out: &mut Vec<u8>) {
    let mut digits = [0u8; 20];
    let mut at = digits.len();
    loop {
        at -= 1;
        digits[at] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[at..]);
}

const BUFFER: usize = 64 * 1024;

pub struct Output {
    sink: RefCell<io::BufWriter<Box<dyn Write>>>,
    error: RefCell<Option<io::Error>>,
    wrote: Cell<bool>,
}

impl Output {
    pub fn new(sink: Box<dyn Write>) -> Self {
        Self {
            sink: RefCell::new(io::BufWriter::with_capacity(BUFFER, sink)),
            error: RefCell::new(None),
            wrote: Cell::new(false),
        }
    }

    /// Write one record. After the first failure further writes are ignored;
    /// [`finish`](Self::finish) reports that failure.
    pub fn record(&self, bytes: &[u8], terminator: &[u8]) {
        self.wrote.set(true);
        self.write(bytes, terminator);
    }

    /// Write part of the transformed document. Unlike [`record`](Self::record)
    /// this does not count as the program having selected something.
    pub fn document(&self, bytes: &[u8]) {
        self.write(bytes, b"");
    }

    #[inline]
    fn write(&self, bytes: &[u8], terminator: &[u8]) {
        if self.failed() {
            return;
        }
        let mut sink = self.sink.borrow_mut();
        let result = sink
            .write_all(bytes)
            .and_then(|()| sink.write_all(terminator));
        if let Err(error) = result {
            *self.error.borrow_mut() = Some(error);
        }
    }

    pub fn bytes(&self, bytes: &[u8]) {
        self.record(bytes, b"");
    }

    pub fn failed(&self) -> bool {
        self.error.borrow().is_some()
    }

    /// Whether any command has printed since the program started.
    pub fn wrote(&self) -> bool {
        self.wrote.get()
    }

    /// [`wrote`](Self::wrote), starting over afterwards.
    pub fn take_wrote(&self) -> bool {
        self.wrote.replace(false)
    }

    /// Flush, then surface the first write failure, if any.
    pub fn finish(&self) -> io::Result<()> {
        if let Some(error) = self.error.borrow_mut().take() {
            return Err(error);
        }
        self.sink.borrow_mut().flush()
    }
}
