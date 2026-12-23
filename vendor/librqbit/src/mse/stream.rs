// Ported from rqbit, https://github.com/ikatson/rqbit
// Upstream: "feat(mse): Message Stream Encryption (MSE) support" by lingdianshiren,
// commit 9b7877cbd884f77c8923e81287b6ed4bf2b2c67f, crates/librqbit/src/mse/stream.rs.
// Licensed under the Apache License, Version 2.0 (see LICENSE in this crate).
// Changes from upstream: the writer no longer buffers ciphertext. Upstream's writer, on a
// retry with ciphertext pending, flushed it and reported the *new* buffer as written,
// so a caller that dropped a pending write and wrote different bytes lost those bytes.
// This writer keeps keystream instead and only uses up what the inner writer accepted.
// Tests added for that case.

//! Transparent RC4 stream wrappers for post-handshake traffic.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use rc4::{Rc4, StreamCipher};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

pub struct Rc4Reader<R> {
    inner: R,
    rc4: Rc4,
}

impl<R> Rc4Reader<R> {
    pub fn new(inner: R, rc4: Rc4) -> Self {
        Self { inner, rc4 }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Rc4Reader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                this.rc4.apply_keystream(&mut buf.filled_mut()[before..]);
                Poll::Ready(Ok(()))
            }
            other => other,
        }
    }
}

/// Largest slice encrypted per `poll_write`. Bigger writes become partial writes, which
/// `write_all` loops over; this bounds the per-connection buffers.
const MAX_WRITE_CHUNK: usize = 16 * 1024;

pub struct Rc4Writer<W> {
    inner: W,
    rc4: Rc4,
    /// Keystream generated ahead of use. `keystream[used..]` is not used yet. Only bytes the
    /// inner writer accepted use it up, so a write that returns Pending, fails or is dropped
    /// leaves the cipher at exactly the stream position the peer expects next, and the next
    /// write (with whatever bytes the caller passes then) is encrypted from there.
    keystream: Vec<u8>,
    used: usize,
    /// Ciphertext of the current call, rebuilt every call so nothing is reported written
    /// that did not come from that call's buffer.
    scratch: Vec<u8>,
}

impl<W> Rc4Writer<W> {
    pub fn new(inner: W, rc4: Rc4) -> Self {
        Self {
            inner,
            rc4,
            keystream: Vec::new(),
            used: 0,
            scratch: Vec::new(),
        }
    }

    fn reserve_keystream(&mut self, len: usize) {
        let available = self.keystream.len() - self.used;
        if available >= len {
            return;
        }
        self.keystream.drain(..self.used);
        self.used = 0;
        let start = self.keystream.len();
        self.keystream.resize(len, 0);
        self.rc4.apply_keystream(&mut self.keystream[start..]);
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Rc4Writer<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if data.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let len = data.len().min(MAX_WRITE_CHUNK);
        this.reserve_keystream(len);
        this.scratch.clear();
        this.scratch.extend(
            data[..len]
                .iter()
                .zip(&this.keystream[this.used..this.used + len])
                .map(|(d, k)| d ^ k),
        );
        match Pin::new(&mut this.inner).poll_write(cx, &this.scratch) {
            Poll::Ready(Ok(accepted)) => {
                let accepted = accepted.min(len);
                this.used += accepted;
                Poll::Ready(Ok(accepted))
            }
            other => other,
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rc4::KeyInit;
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};
    use tokio::io::AsyncWriteExt;

    enum Action {
        Pending,
        Limit(usize),
        Error,
    }

    struct FaultWriter {
        actions: VecDeque<Action>,
        bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl AsyncWrite for FaultWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.actions.pop_front() {
                Some(Action::Pending) => {
                    cx.waker().wake_by_ref();
                    Poll::Pending
                }
                Some(Action::Error) => Poll::Ready(Err(io::Error::other("injected write failure"))),
                Some(Action::Limit(limit)) => {
                    let count = limit.min(data.len());
                    if let Ok(mut bytes) = self.bytes.lock() {
                        bytes.extend_from_slice(&data[..count]);
                    }
                    Poll::Ready(Ok(count))
                }
                None => {
                    if let Ok(mut bytes) = self.bytes.lock() {
                        bytes.extend_from_slice(data);
                    }
                    Poll::Ready(Ok(data.len()))
                }
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    fn expected(key: &[u8], plaintext: &[u8]) -> Vec<u8> {
        let mut bytes = plaintext.to_vec();
        rc4::Rc4::new_from_slice(key)
            .unwrap()
            .apply_keystream(&mut bytes);
        bytes
    }

    #[tokio::test]
    async fn pending_and_short_writes_preserve_state() -> io::Result<()> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::from([Action::Pending, Action::Limit(3)]),
            bytes: sink.clone(),
        };
        let key = b"writer-state";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        writer.write_all(b"abcdefgh").await?;
        let actual = sink
            .lock()
            .map_err(|_| io::Error::other("poisoned test lock"))?
            .clone();
        assert_eq!(actual, expected(key, b"abcdefgh"));
        Ok(())
    }

    #[tokio::test]
    async fn write_error_propagates() -> io::Result<()> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::from([Action::Error]),
            bytes: sink.clone(),
        };
        let key = b"writer-error";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        // An underlying write error propagates to the caller; nothing is
        // accepted by the sink and no keystream is used up.
        assert!(writer.write(b"discarded").await.is_err());
        assert_eq!(
            sink.lock()
                .map_err(|_| io::Error::other("poisoned test lock"))?
                .len(),
            0
        );
        Ok(())
    }
    #[tokio::test]
    async fn repeated_pending_does_not_reencrypt() -> io::Result<()> {
        // The underlying writer returns Pending several times before accepting
        // data. Rc4Writer must not re-encrypt the caller's plaintext on retry
        // (the ciphertext is buffered once), and the final bytes must match
        // the single-pass RC4 encryption.
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::from([Action::Pending, Action::Pending, Action::Pending]),
            bytes: sink.clone(),
        };
        let key = b"pending-retry";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        writer.write_all(b"persistent data").await?;
        let actual = sink
            .lock()
            .map_err(|_| io::Error::other("poisoned test lock"))?
            .clone();
        assert_eq!(actual, expected(key, b"persistent data"));
        Ok(())
    }

    fn decrypt(key: &[u8], ciphertext: &[u8]) -> Vec<u8> {
        expected(key, ciphertext)
    }

    /// Accepts one byte per `poll_write` and returns Pending on every other call.
    struct TrickleWriter {
        pending_next: bool,
        bytes: Arc<Mutex<Vec<u8>>>,
    }

    impl AsyncWrite for TrickleWriter {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            data: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.pending_next = !self.pending_next;
            if !self.pending_next {
                cx.waker().wake_by_ref();
                return Poll::Pending;
            }
            if let Ok(mut bytes) = self.bytes.lock() {
                bytes.push(data[0]);
            }
            Poll::Ready(Ok(1))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn one_byte_writes_with_pending_round_trip() -> io::Result<()> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = TrickleWriter {
            pending_next: false,
            bytes: sink.clone(),
        };
        let key = b"trickle";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        writer.write_all(b"first message").await?;
        writer.write_all(b", second").await?;
        let actual = sink.lock().unwrap().clone();
        assert_eq!(decrypt(key, &actual), b"first message, second");
        Ok(())
    }

    /// Polls one `poll_write` and returns what it gave, like a future that is dropped after
    /// one poll.
    fn poll_once<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> Poll<io::Result<usize>> {
        let waker = futures::task::noop_waker();
        let mut cx = Context::from_waker(&waker);
        Pin::new(writer).poll_write(&mut cx, data)
    }

    #[test]
    fn dropped_pending_write_then_different_bytes_loses_nothing() {
        // A write returns Pending and its future is dropped; the caller then writes
        // different bytes. The peer must decrypt exactly the second buffer, and every byte
        // reported written must be on the wire.
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::from([Action::Pending]),
            bytes: sink.clone(),
        };
        let key = b"dropped-write";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        assert!(poll_once(&mut writer, b"never sent").is_pending());
        match poll_once(&mut writer, b"sent instead") {
            Poll::Ready(Ok(n)) => assert_eq!(n, b"sent instead".len()),
            other => panic!("expected the second write to complete, got {other:?}"),
        }
        let actual = sink.lock().unwrap().clone();
        assert_eq!(decrypt(key, &actual), b"sent instead");
    }

    #[test]
    fn partial_write_then_different_bytes_keeps_accepted_prefix() {
        // The first call is partly accepted (3 bytes reported written), then the caller
        // gives up on the rest and writes something else. The peer must see exactly the
        // 3 accepted bytes followed by the second buffer.
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::from([Action::Limit(3), Action::Pending]),
            bytes: sink.clone(),
        };
        let key = b"partial-write";
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        match poll_once(&mut writer, b"abcdef") {
            Poll::Ready(Ok(n)) => assert_eq!(n, 3),
            other => panic!("expected a partial write, got {other:?}"),
        }
        assert!(poll_once(&mut writer, b"def").is_pending());
        match poll_once(&mut writer, b"XYZ") {
            Poll::Ready(Ok(n)) => assert_eq!(n, 3),
            other => panic!("expected the write to complete, got {other:?}"),
        }
        let actual = sink.lock().unwrap().clone();
        assert_eq!(decrypt(key, &actual), b"abcXYZ");
    }

    #[tokio::test]
    async fn large_write_is_split_and_round_trips() -> io::Result<()> {
        let sink = Arc::new(Mutex::new(Vec::new()));
        let inner = FaultWriter {
            actions: VecDeque::new(),
            bytes: sink.clone(),
        };
        let key = b"large-write";
        let data: Vec<u8> = (0..(MAX_WRITE_CHUNK * 2 + 17)).map(|i| i.to_le_bytes()[0]).collect();
        let mut writer = Rc4Writer::new(inner, rc4::Rc4::new_from_slice(key).unwrap());
        writer.write_all(&data).await?;
        let actual = sink.lock().unwrap().clone();
        assert_eq!(decrypt(key, &actual), data);
        Ok(())
    }
}
