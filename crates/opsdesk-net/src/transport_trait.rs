//! Transport capabilities layered on top of the wire `MessageIo` contract.
//!
//! `aerlyn-wire` owns message framing and the protocol engine. Socket-level
//! capabilities (TCP downgrade, async video pump, QUIC datagrams and stream
//! priorities) are implementation details of `opsdesk-net` and must not leak
//! back into the wire crate.

use std::io;
use std::time::Duration;

use aerlyn_wire::memory::{ChoppyConnection, MemoryConnection};
use aerlyn_wire::transport::MessageIo;

/// Extended transport surface used by the reference sessions.
pub trait Transport: MessageIo {
    fn recv_channel(&mut self, _channel: u8) -> io::Result<Option<Vec<u8>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "recv_channel is not supported by this transport",
        ))
    }

    fn last_channel(&self) -> Option<u8> {
        None
    }

    fn supports_async_video(&self) -> bool {
        false
    }

    fn send_video_batch(&mut self, frames: Vec<Vec<u8>>) -> io::Result<()> {
        for frame in frames {
            self.send(&frame)?;
        }
        Ok(())
    }

    fn is_tcp(&self) -> bool {
        false
    }

    fn set_stream_priorities(&mut self, _priorities: [i32; 8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "stream priorities are not supported by this transport",
        ))
    }

    fn stream_priorities(&self) -> Option<[i32; 8]> {
        None
    }

    fn send_datagram(&mut self, _data: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "datagrams are not supported by this transport",
        ))
    }

    fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "datagrams are not supported by this transport",
        ))
    }

    fn max_datagram_size(&self) -> usize {
        0
    }

    fn recv_timeout_datagram(&mut self, _timeout: Duration) -> io::Result<Option<Vec<u8>>> {
        self.recv_datagram()
    }
}

impl Transport for MemoryConnection {
    fn send_datagram(&mut self, data: &[u8]) -> io::Result<()> {
        MemoryConnection::send_datagram_raw(self, data)
    }

    fn recv_datagram(&mut self) -> io::Result<Option<Vec<u8>>> {
        MemoryConnection::recv_datagram_raw(self)
    }

    fn max_datagram_size(&self) -> usize {
        MemoryConnection::max_datagram_size_raw(self)
    }
}

impl Transport for ChoppyConnection {}
