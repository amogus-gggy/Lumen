//! Bounded byte streams used by a terminal's master and slave endpoints.

pub struct Queue<const N: usize> {
    bytes: [u8; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Queue<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            head: 0,
            len: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn space(&self) -> usize {
        N - self.len
    }

    pub fn push(&mut self, bytes: &[u8]) -> usize {
        let count = bytes.len().min(self.space());
        for &byte in &bytes[..count] {
            self.bytes[(self.head + self.len) % N] = byte;
            self.len += 1;
        }
        count
    }

    pub fn pop(&mut self, output: &mut [u8]) -> usize {
        let count = output.len().min(self.len);
        for byte in &mut output[..count] {
            *byte = self.bytes[self.head];
            self.head = (self.head + 1) % N;
            self.len -= 1;
        }
        count
    }
}

/// One half of the channel. Closing the writer preserves already queued bytes;
/// once drained, the reader observes EOF rather than waiting for more data.
pub struct Stream<const N: usize> {
    queue: Queue<N>,
    closed: bool,
}

impl<const N: usize> Stream<N> {
    pub const fn new() -> Self {
        Self {
            queue: Queue::new(),
            closed: false,
        }
    }
    pub fn close(&mut self) {
        self.closed = true;
    }
    pub fn is_closed(&self) -> bool {
        self.closed
    }
    pub fn readable(&self) -> bool {
        self.closed || !self.queue.is_empty()
    }
    pub fn space(&self) -> usize {
        self.queue.space()
    }
    pub fn push(&mut self, bytes: &[u8]) -> usize {
        if self.closed {
            0
        } else {
            self.queue.push(bytes)
        }
    }
    pub fn pop(&mut self, output: &mut [u8]) -> Option<usize> {
        let count = self.queue.pop(output);
        if count != 0 || self.closed {
            Some(count)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Queue, Stream};

    #[test]
    fn preserves_order_across_wrap_and_full_buffer() {
        let mut queue = Queue::<4>::new();
        assert_eq!(queue.push(b"abcde"), 4);
        assert_eq!(queue.push(b"x"), 0);
        let mut first = [0; 2];
        assert_eq!(queue.pop(&mut first), 2);
        assert_eq!(&first, b"ab");
        assert_eq!(queue.push(b"efg"), 2);
        let mut rest = [0; 8];
        assert_eq!(queue.pop(&mut rest), 4);
        assert_eq!(&rest[..4], b"cdef");
        assert_eq!(queue.pop(&mut rest), 0);
    }
    #[test]
    fn close_drains_input_before_eof_and_rejects_writes() {
        let mut stream = Stream::<4>::new();
        let mut bytes = [0; 4];
        assert!(!stream.readable());
        assert_eq!(stream.pop(&mut bytes), None);
        assert_eq!(stream.push(b"abc"), 3);
        stream.close();
        assert_eq!(stream.push(b"d"), 0);
        assert_eq!(stream.pop(&mut bytes[..2]), Some(2));
        assert_eq!(&bytes[..2], b"ab");
        assert_eq!(stream.pop(&mut bytes), Some(1));
        assert_eq!(bytes[0], b'c');
        assert!(stream.readable());
        assert_eq!(stream.pop(&mut bytes), Some(0));
    }
}
