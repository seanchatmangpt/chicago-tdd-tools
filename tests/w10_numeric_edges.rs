//! W10 numeric edge laws: saturation/clamping at integer extremes across swarm, `test_utils`,
//! `validation::performance` and (feature `rig-compiler`) the `copper_bird` codec.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::print_stderr)]
// JUSTIFICATION: integration test code only

use chicago_tdd_tools::core::test_utils::{RetryConfig, TestData};
use chicago_tdd_tools::swarm::SwarmMember;
use chicago_tdd_tools::validation::performance::benchmark;
use std::time::Duration;

// ---- (a) swarm reputation ----

#[test]
fn reputation_stays_in_0_to_100_at_extreme_deltas() {
    let deltas = [0, 1, -1, 50, -50, i32::MAX, i32::MIN, i32::MAX - 1, i32::MIN + 1];
    for start in [0_u32, 1, 50, 99, 100, 101, u32::MAX] {
        for delta in deltas {
            let mut m = SwarmMember::new("a".to_string(), "A".to_string());
            m.reputation = start;
            m.update_reputation(delta);
            assert!(m.reputation <= 100, "start={start} delta={delta} -> {}", m.reputation);
        }
    }
}

#[test]
fn reputation_extreme_deltas_clamp_to_bounds() {
    let mut m = SwarmMember::new("a".to_string(), "A".to_string());
    m.update_reputation(i32::MIN);
    assert_eq!(m.reputation, 0);
    m.update_reputation(i32::MAX);
    assert_eq!(m.reputation, 100);
    m.reputation = u32::MAX;
    m.update_reputation(i32::MIN);
    // u32::MAX + i32::MIN is far above 100 in i64, so it clamps to 100, not 0.
    assert_eq!(m.reputation, 100);
    m.reputation = u32::MAX;
    m.update_reputation(i32::MAX);
    assert_eq!(m.reputation, 100);
}

// ---- (b) test_utils ----

#[test]
fn exponential_backoff_through_attempt_31_does_not_panic() {
    // Zero base delay: the doubling multiplier is exercised (2^0..2^31) with no wall-clock cost.
    let cfg = RetryConfig::new()
        .with_max_attempts(33)
        .with_delay(Duration::ZERO)
        .with_exponential_backoff();
    let mut calls = 0_usize;
    let result: Result<(), usize> = cfg.retry(|| {
        calls += 1;
        Err(calls)
    });
    assert_eq!(result, Err(33));
    assert_eq!(calls, 33);
}

#[test]
fn exponential_backoff_cap_beyond_attempt_31_is_skipped_loudly() {
    // Attempts >= 32 hit the 3600s cap via thread::sleep; the cap is observable only by
    // blocking for an hour and the API exposes no delay accessor. Not testable without a sleep.
    eprintln!(
        "[SKIP] RetryConfig attempts 32/1000: cap delay (3600s) is only observable by sleeping; \
         no pub delay accessor"
    );
}

#[test]
fn sequence_near_i32_max_with_huge_count_does_not_overflow() {
    // Start near MAX, count small but crossing the boundary: end bound saturates.
    let v = TestData::sequence(i32::MAX - 3, 10);
    assert_eq!(v, vec![i32::MAX - 3, i32::MAX - 2, i32::MAX - 1]);
    // Huge count at the very top is empty (start == saturated end), no overflow.
    assert!(TestData::sequence(i32::MAX, usize::MAX).is_empty());
    // Negative start with a count beyond i32 range clamps to i32::MAX elements' bound; verify
    // only the bounded prefix to avoid materializing billions of items.
    assert!(TestData::sequence(i32::MAX - 1, usize::MAX) == vec![i32::MAX - 1]);
    assert!(TestData::sequence(5, 0).is_empty());
}

// ---- (c) validation::performance ----

#[test]
fn benchmark_small_and_zero_iterations_report_consistently() {
    let r = benchmark("zero", 0, || 1_u8);
    assert_eq!(r.iterations, 0);
    assert_eq!(r.total_ticks, 0);

    let r = benchmark("small", 64, || 1_u8);
    assert_eq!(r.iterations, 64);
    assert!(r.min_ticks <= r.p50_ticks && r.p50_ticks <= r.max_ticks);
}

#[test]
fn benchmark_huge_iterations_is_skipped_loudly() {
    // benchmark() loops `iterations` times and takes no early-exit hook, so u64::MAX/2 would
    // never terminate; the bounded pre-allocation (cap 1<<20) is not observable via pub API.
    eprintln!(
        "[SKIP] benchmark(iterations=u64::MAX/2): API has no short-circuit; prealloc cap not \
         observable from pub API"
    );
}

// ---- (d) copper_bird codec ----

#[cfg(feature = "rig-compiler")]
mod copper_bird_edges {
    use chicago_tdd_tools::rig_compiler::copper_bird::codec::SpaceWirePacket;
    use chicago_tdd_tools::rig_compiler::copper_bird::codec::{
        decode_frame, encode_arinc653, encode_can_fd, encode_space_wire, Arinc653Message,
        BusFrameKind, CanFdFrame, DecodeFault, FuelMeter, WireKind,
    };

    const BIG: usize = 70_000;
    const MAX: usize = 65_535;

    #[test]
    fn space_wire_oversize_payload_round_trips_clamped() {
        let pkt = SpaceWirePacket { header: 0x11, payload: vec![0xAB; BIG] };
        let wire = encode_space_wire(&pkt);
        // header + 2 len + body + crc8
        assert_eq!(wire.len(), 4 + MAX);
        assert_eq!(&wire[1..3], &[0xFF, 0xFF]);
        let mut fuel = FuelMeter::new(u64::MAX);
        match decode_frame(WireKind::SpaceWire, &wire, &mut fuel) {
            Ok(BusFrameKind::SpaceWire(p)) => {
                assert_eq!(p.header, 0x11);
                assert_eq!(p.payload.len(), MAX);
            }
            other => panic!("expected SpaceWire round trip, got {other:?}"),
        }
    }

    #[test]
    fn arinc653_oversize_payload_round_trips_clamped() {
        let msg = Arinc653Message { partition: 3, tick: 7, payload: vec![0x5A; BIG] };
        let wire = encode_arinc653(&msg);
        // tag, partition, tick(4), len(2), body, crc16
        assert_eq!(wire.len(), 10 + MAX);
        assert_eq!(&wire[6..8], &[0xFF, 0xFF]);
        let mut fuel = FuelMeter::new(u64::MAX);
        match decode_frame(WireKind::Arinc653, &wire, &mut fuel) {
            Ok(BusFrameKind::Arinc653(m)) => {
                assert_eq!(m.partition, 3);
                assert_eq!(m.tick, 7);
                assert_eq!(m.payload.len(), MAX);
            }
            other => panic!("expected Arinc653 round trip, got {other:?}"),
        }
    }

    #[test]
    fn can_fd_oversize_payload_clamps_to_protocol_max() {
        let frame = CanFdFrame { id: 1, dlc: 64, payload: vec![1; BIG] };
        let wire = encode_can_fd(&frame);
        assert_eq!(wire.len(), 9 + 64);
    }

    #[test]
    fn arinc664_truncated_buffer_yields_typed_truncated_fault() {
        for len in [0_usize, 1, 13, 14, 20, 63] {
            let bytes = vec![0_u8; len];
            let mut fuel = FuelMeter::new(u64::MAX);
            let got = decode_frame(WireKind::Arinc664, &bytes, &mut fuel);
            assert!(
                matches!(got, Err(DecodeFault::Truncated { .. })),
                "len={len}: expected Truncated, got {got:?}"
            );
        }
    }
}
