use super::*;

type Calls = Vec<(u64, usize)>;

fn sink<'a>(calls: &'a mut Calls, disk: &'a mut Vec<u8>) -> impl FnMut(&[u8], u64) -> io::Result<()> + 'a {
    move |b, off| {
        calls.push((off, b.len()));
        let end = off as usize + b.len();
        if disk.len() < end {
            disk.resize(end, 0);
        }
        disk[off as usize..end].copy_from_slice(b);
        Ok(())
    }
}

#[test]
fn a_full_buffer_is_written_in_one_call_at_its_start() {
    let (mut calls, mut disk) = (Vec::new(), Vec::new());
    let mut w = sink(&mut calls, &mut disk);
    let mut b = WriteBuf::new(0);
    let now = Instant::now();
    let chunk = vec![7u8; 16 * 1024];
    for _ in 0..(WRITE_BUF_BYTES / chunk.len() - 1) {
        b.push(&chunk, now, &mut w).unwrap();
    }
    assert_eq!(b.written(), 0, "nothing written before the buffer is full");
    b.push(&chunk, now, &mut w).unwrap();
    assert_eq!(b.written(), WRITE_BUF_BYTES as u64);
    assert_eq!(b.pending(), 0);
    drop(w);
    assert_eq!(calls, vec![(0, WRITE_BUF_BYTES)]);
}

#[test]
fn an_explicit_flush_writes_the_partial_buffer_and_an_empty_flush_writes_nothing() {
    let (mut calls, mut disk) = (Vec::new(), Vec::new());
    let mut w = sink(&mut calls, &mut disk);
    let mut b = WriteBuf::new(0);
    b.flush(&mut w).unwrap();
    b.push(&[1, 2, 3], Instant::now(), &mut w).unwrap();
    assert_eq!((b.written(), b.received()), (0, 3));
    b.flush(&mut w).unwrap();
    assert_eq!((b.written(), b.received()), (3, 3));
    b.flush(&mut w).unwrap();
    drop(w);
    assert_eq!(calls, vec![(0, 3)]);
    assert_eq!(disk, vec![1, 2, 3]);
}

#[test]
fn offsets_stay_right_across_partial_fills_and_a_resume_offset() {
    let (mut calls, mut disk) = (Vec::new(), Vec::new());
    let mut w = sink(&mut calls, &mut disk);
    let mut b = WriteBuf::new(1000);
    let now = Instant::now();
    let data: Vec<u8> = (0..(WRITE_BUF_BYTES * 2 + 123)).map(|i| (i % 251) as u8).collect();
    // Odd-sized pieces that straddle the buffer edge.
    for piece in data.chunks(70_001) {
        b.push(piece, now, &mut w).unwrap();
    }
    b.flush(&mut w).unwrap();
    assert_eq!(b.written(), 1000 + data.len() as u64);
    drop(w);
    assert_eq!(calls, vec![(1000, WRITE_BUF_BYTES), (1000 + WRITE_BUF_BYTES as u64, WRITE_BUF_BYTES), (1000 + 2 * WRITE_BUF_BYTES as u64, 123)]);
    assert_eq!(&disk[1000..], &data[..]);
}

#[test]
fn written_never_exceeds_what_reached_the_disk() {
    use std::cell::Cell;
    let disk_len = Cell::new(0u64);
    let fail = Cell::new(false);
    let mut w = |b: &[u8], off: u64| -> io::Result<()> {
        if fail.get() {
            return Err(io::Error::new(io::ErrorKind::Other, "disk"));
        }
        disk_len.set(disk_len.get().max(off + b.len() as u64));
        Ok(())
    };
    let mut b = WriteBuf::new(0);
    let now = Instant::now();
    b.push(&vec![0u8; 200_000], now, &mut w).unwrap();
    assert!(b.written() <= disk_len.get() && b.written() == 0);
    b.push(&vec![0u8; 200_000], now, &mut w).unwrap();
    assert_eq!(b.written(), 0, "400_000 bytes is still below the buffer size, so still buffered");
    // Fill past the edge while the disk fails: the persisted position must not move.
    fail.set(true);
    let before = b.written();
    assert!(b.push(&vec![0u8; WRITE_BUF_BYTES], now, &mut w).is_err());
    assert_eq!(b.written(), before);
    assert!(b.flush(&mut w).is_err());
    assert_eq!(b.written(), before);
    fail.set(false);
    b.flush(&mut w).unwrap();
    assert_eq!(b.written(), b.received());
    assert!(b.written() <= disk_len.get());
}

#[test]
fn a_waiting_buffer_becomes_due_after_the_max_age() {
    let (mut calls, mut disk) = (Vec::new(), Vec::new());
    let mut w = sink(&mut calls, &mut disk);
    let mut b = WriteBuf::new(0);
    let t0 = Instant::now();
    assert!(!b.due(t0 + Duration::from_secs(10)), "empty is never due");
    b.push(&[9], t0, &mut w).unwrap();
    assert!(!b.due(t0 + WRITE_BUF_MAX_AGE - Duration::from_millis(1)));
    assert!(b.due(t0 + WRITE_BUF_MAX_AGE));
    b.flush(&mut w).unwrap();
    assert!(!b.due(t0 + Duration::from_secs(10)));
}
