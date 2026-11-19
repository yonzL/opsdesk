//! 内存回环连接：给 service/client 的测试与示例用，不涉及真实网络。

use std::io;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::transport::Connection;

pub struct MemoryConnection {
    tx: Option<Sender<Vec<u8>>>,
    rx: Receiver<Vec<u8>>,
    dgram_tx: Option<Sender<Vec<u8>>>,
    dgram_rx: Receiver<Vec<u8>>,
    closed: bool,
}

/// 建立一对互通的连接：A 的 send 到 B 的 recv，反之亦然。
pub fn pair() -> (MemoryConnection, MemoryConnection) {
    let (a_tx, a_rx) = mpsc::channel();
    let (b_tx, b_rx) = mpsc::channel();
    let (a_dgram_tx, a_dgram_rx) = mpsc::channel();
    let (b_dgram_tx, b_dgram_rx) = mpsc::channel();
    (
        MemoryConnection {
            tx: Some(a_tx),
            rx: b_rx,
            dgram_tx: Some(a_dgram_tx),
            dgram_rx: b_dgram_rx,
            closed: false,
        },
        MemoryConnection {
            tx: Some(b_tx),
            rx: a_rx,
            dgram_tx: Some(b_dgram_tx),
            dgram_rx: a_dgram_rx,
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

    fn recv_timeout(&mut self, timeout: std::time::Duration) -> io::Result<Option<Vec<u8>>> {
        match self.rx.recv_timeout(timeout) {
            Ok(msg) => Ok(Some(msg)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "memory receive timed out",
            )),
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Ok(None),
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

    fn send_datagram(&mut self, data: &[u8]) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"));
        }
        if data.len() > self.max_datagram_size() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "datagram exceeds 1200 bytes",
            ));
        }
        let tx = self
            .dgram_tx
            .as_ref()
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
        tx.send(data.to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "peer closed"))
    }

    fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        match self.dgram_rx.try_recv() {
            Ok(msg) => Ok(Some(msg)),
            Err(mpsc::TryRecvError::Empty | mpsc::TryRecvError::Disconnected) => Ok(None),
        }
    }

    fn max_datagram_size(&self) -> usize {
        1200
    }

    fn close(&mut self) -> io::Result<()> {
        self.closed = true;
        self.tx = None;
        self.dgram_tx = None;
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
    fn datagram_roundtrip() {
        let (mut a, mut b) = pair();
        a.send_datagram(b"audio").unwrap();
        assert_eq!(b.recv_datagram().unwrap(), Some(b"audio".to_vec()));
        assert_eq!(a.recv_datagram().unwrap(), None);
    }

    #[test]
    fn close_makes_peer_eof() {
        let (mut a, mut b) = pair();
        a.close().unwrap();
        assert_eq!(b.recv().unwrap(), None);
    }
}
