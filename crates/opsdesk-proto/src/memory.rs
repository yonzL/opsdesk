//! 内存回环连接：给 service/client 的测试与示例用，不涉及真实网络。

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::transport::Connection;

pub struct MemoryConnection {
    tx: Option<Sender<Vec<u8>>>,
    rx: Receiver<Vec<u8>>,
    closed: bool,
}

/// 建立一对互通的连接：A 的 send 到 B 的 recv，反之亦然。
pub fn pair() -> (MemoryConnection, MemoryConnection) {
    let (a_tx, a_rx) = mpsc::channel();
    let (b_tx, b_rx) = mpsc::channel();
    (
        MemoryConnection {
            tx: Some(a_tx),
            rx: b_rx,
            closed: false,
        },
        MemoryConnection {
            tx: Some(b_tx),
            rx: a_rx,
            closed: false,
        },
    )
}

impl Connection for MemoryConnection {
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self.rx.recv() {
            Ok(msg) => Ok(Some(msg)),
            Err(_) => Ok(None),
        }
    }

    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        let tx = self
            .tx
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
        tx.send(bytes.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "peer closed"))
    }

    fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        self.tx = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_roundtrip() {
        let (mut a, mut b) = pair();
        a.send(b"hello").unwrap();
        assert_eq!(b.recv().unwrap(), Some(b"hello".to_vec()));
        b.send(b"world").unwrap();
        assert_eq!(a.recv().unwrap(), Some(b"world".to_vec()));
    }

    #[test]
    fn close_makes_peer_eof() {
        let (mut a, mut b) = pair();
        a.close().unwrap();
        assert_eq!(b.recv().unwrap(), None);
    }
}
