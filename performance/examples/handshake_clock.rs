//! Real-clock handshake measurement (T3 gate harness).
//! Plays a 2 s performance on a std Instant clock, polling like the
//! companion's 33 ms tick: (a) ack delivered at clip end -> release
//! measured; (b) ack withheld -> timeout release measured against
//! the stated bound (duration + TIMEOUT_MARGIN_MS).
use ache_performance::{InputVerdict, Performance, Release, TIMEOUT_MARGIN_MS};
use std::time::{Duration, Instant};

fn run(withhold: bool) -> (u64, Release) {
    let epoch = Instant::now();
    let now = |e: &Instant| e.elapsed().as_millis() as u64;
    let mut p = Performance::new();
    p.queue(2_000, now(&epoch)).unwrap();
    let mut held_seen = false;
    loop {
        let t = now(&epoch);
        if t > 400 && t < 1_900 {
            assert_eq!(p.try_input(t), InputVerdict::Held);
            held_seen = true;
        }
        if !withhold && t >= 2_000 {
            let r = p.acknowledge(t).expect("ack releases");
            assert!(held_seen);
            return (t, r);
        }
        if let Some(r) = p.poll(t) {
            assert!(held_seen);
            return (t, r);
        }
        assert!(t < 10_000, "wait must be bounded");
        std::thread::sleep(Duration::from_millis(33));
    }
}

fn main() {
    let (t, r) = run(false);
    println!("ack run: released at {t} ms -> {r:?}");
    assert!(matches!(r, Release::Completed { .. }));
    assert!(t >= 2_000 && t < 2_000 + TIMEOUT_MARGIN_MS);
    let (t, r) = run(true);
    println!("withheld run: released at {t} ms -> {r:?}");
    match r {
        Release::Timeout { bound_ms, .. } => {
            assert_eq!(bound_ms, 2_000 + TIMEOUT_MARGIN_MS);
            assert!(t >= bound_ms && t <= bound_ms + 66, "release at the bound, tick-quantized");
        }
        other => panic!("expected timeout, got {other:?}"),
    }
    println!("handshake_clock: PASS");
}
