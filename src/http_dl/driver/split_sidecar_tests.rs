use super::*;
use super::super::sidecar::Segment;

fn split() -> Sidecar {
    let mut sc = Sidecar::new("https://example.com/f.bin", "f.bin", Some(400), Some("\"v1\"".into()));
    sc.segments = vec![
        Segment { start: 0, end: 99, pos: 10 },
        Segment { start: 100, end: 199, pos: 200 },
        Segment { start: 200, end: 299, pos: 250 },
        Segment { start: 300, end: 399, pos: 400 },
    ];
    sc
}

#[test]
fn split_sidecar_is_never_overwritten_with_the_sum_of_its_parts() {
    let sc = split();
    assert!(sc.is_split());
    // held after a restart is the sum (10 + 100 + 50 + 100), far past the contiguous prefix (10).
    assert_eq!(sc.held(), 260);
    assert_eq!(single_pos_to_write(Some(&sc), sc.held()), None);
}

#[test]
fn single_or_missing_sidecar_records_held() {
    let mut one = Sidecar::new("https://example.com/f.bin", "f.bin", Some(400), Some("\"v1\"".into()));
    one.set_single_pos(120);
    assert!(!one.is_split());
    assert_eq!(single_pos_to_write(Some(&one), 150), Some(150));
    assert_eq!(single_pos_to_write(None, 150), Some(150));
}
