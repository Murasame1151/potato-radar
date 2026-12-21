//! How long each call to the shared cache took in the end, from its start to its answer's body (the key, a second
use relay_proto::{CallTally, CALL_KINDS, HEDGE_MS, MOST_CALL_MS};
#[cfg(not(test))]
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Outcome {
    /// What was asked for came back.
    Answered,
    /// The server answered with an HTTP error (429 among them).
    Refused,
    /// Ran out of time: connecting, the answer, or the call's deadline.
    TimedOut,
    /// Could not connect, or broke off otherwise.
    Failed,
}

/// The server answered with this HTTP status instead.
#[derive(Debug)]
pub(crate) struct Answered(pub u16);

impl std::fmt::Display for Answered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the cache answered HTTP {}", self.0)
    }
}

impl std::error::Error for Answered {}

/// What a failed call ran into.
pub(crate) fn outcome_of(e: &anyhow::Error) -> Outcome {
    if e.chain().any(|c| c.is::<Answered>()) {
        return Outcome::Refused;
    }
    if let Some(r) = e.chain().find_map(|c| c.downcast_ref::<reqwest::Error>()) {
        return if r.is_timeout() {
            Outcome::TimedOut
        } else if r.is_status() {
            Outcome::Refused
        } else {
            Outcome::Failed
        };
    }
    if e.chain().any(|c| c.is::<tokio::time::error::Elapsed>() || matches!(c.to_string().as_str(), "deadline elapsed" | "pack upload deadline elapsed")) {
        return Outcome::TimedOut;
    }
    Outcome::Failed
}

/// Calls kept per kind while no beat takes them (匿名统计 off, or the server out of reach): past this the oldest go.
const MOST_KEPT: usize = 5_000;

struct Call {
    at: Instant,
    ms: u32,
    outcome: Outcome,
    late: bool,
}

type Kept = [Vec<Call>; CALL_KINDS.len()];

/// By `CALL_KINDS`.
#[cfg(not(test))]
static CALLS: Mutex<Kept> = Mutex::new([const { Vec::new() }; CALL_KINDS.len()]);

#[cfg(not(test))]
fn with_calls<R>(f: impl FnOnce(&mut Kept) -> R) -> R {
    f(&mut CALLS.lock().unwrap())
}

// Tests run side by side, each on its thread: each keeps its own calls.
#[cfg(test)]
thread_local! {
    static CALLS: std::cell::RefCell<Kept> = const { std::cell::RefCell::new([const { Vec::new() }; CALL_KINDS.len()]) };
}

#[cfg(test)]
fn with_calls<R>(f: impl FnOnce(&mut Kept) -> R) -> R {
    CALLS.with(|c| f(&mut c.borrow_mut()))
}

/// A call of `kind` (one of `CALL_KINDS`; any other is not kept) took `took` and ended so.
pub(crate) fn record(kind: &str, took: Duration, outcome: Outcome) {
    record_with(kind, took, outcome, kind == "lookup" && took.as_millis() > u128::from(HEDGE_MS));
}

pub(crate) fn record_with(kind: &str, took: Duration, outcome: Outcome, late: bool) {
    let Some(i) = CALL_KINDS.iter().position(|k| *k == kind) else { return };
    let ms = took.as_millis().min(MOST_CALL_MS as u128) as u32;
    let late = kind == "lookup" && late;
    with_calls(|calls| {
        let kept = &mut calls[i];
        if kept.len() >= MOST_KEPT {
            kept.drain(..kept.len() + 1 - MOST_KEPT);
        }
        kept.push(Call { at: Instant::now(), ms, outcome, late });
    });
}

/// The calls not yet taken, a tally a kind, and the moment they were read (for `sent`).
pub(crate) fn hour() -> (Vec<CallTally>, Instant) {
    with_calls(|calls| (CALL_KINDS.iter().zip(calls.iter()).filter(|(_, c)| !c.is_empty()).map(|(kind, c)| tally(kind, c)).collect(), Instant::now()))
}

/// A beat took the tallies `hour` read at `upto`: those calls are not sent again.
pub(crate) fn sent(upto: Instant) {
    with_calls(|calls| calls.iter_mut().for_each(|c| c.retain(|c| c.at > upto)));
}

fn tally(kind: &str, calls: &[Call]) -> CallTally {
    let mut ms: Vec<u32> = calls.iter().map(|c| c.ms).collect();
    ms.sort_unstable();
    // nearest rank: the smallest time at least `p` of the calls took no longer than
    let pct = |p: f64| ms[((ms.len() as f64 * p).ceil() as usize).clamp(1, ms.len()) - 1];
    let count = |o: Outcome| calls.iter().filter(|c| c.outcome == o).count() as u32;
    CallTally {
        kind: kind.into(),
        calls: calls.len() as u32,
        late: calls.iter().filter(|c| c.late).count() as u32,
        timed_out: count(Outcome::TimedOut),
        failed: count(Outcome::Failed),
        refused: count(Outcome::Refused),
        p50_ms: pct(0.5),
        p90_ms: pct(0.9),
        max_ms: ms[ms.len() - 1],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tallies count each outcome, call a lookup late past `HEDGE_MS` only, and are sound for the server; what a beat
    /// took is not sent again, what came after is.
    #[test]
    fn tallies_count_outcomes_and_a_beat_takes_them_once() {
        for (ms, o) in [(100, Outcome::Answered), (200, Outcome::Answered), (900, Outcome::Answered), (3000, Outcome::TimedOut), (40, Outcome::Refused)] {
            record("lookup", Duration::from_millis(ms), o);
        }
        record("pack", Duration::from_millis(1500), Outcome::Failed);
        record("nope", Duration::from_millis(1), Outcome::Answered);
        let (t, upto) = hour();
        let lookup = t.iter().find(|t| t.kind == "lookup").unwrap();
        assert_eq!((lookup.calls, lookup.late, lookup.timed_out, lookup.refused, lookup.failed), (5, 2, 1, 1, 0));
        assert_eq!((lookup.p50_ms, lookup.p90_ms, lookup.max_ms), (200, 3000, 3000));
        let pack = t.iter().find(|t| t.kind == "pack").unwrap();
        assert_eq!((pack.calls, pack.late, pack.failed), (1, 0, 1));
        assert_eq!(t.len(), 2);
        assert!(t.iter().all(CallTally::sound), "{t:?}");
        record("beat", Duration::from_millis(5), Outcome::Answered);
        sent(upto);
        let (t, _) = hour();
        assert_eq!(t.iter().map(|t| (t.kind.as_str(), t.calls)).collect::<Vec<_>>(), [("beat", 1)]);
    }

    /// Kept calls stop at `MOST_KEPT` a kind, the oldest going.
    #[test]
    fn calls_kept_while_no_beat_takes_them_are_bounded() {
        for i in 0..MOST_KEPT + 10 {
            record("upload", Duration::from_millis(i as u64), Outcome::Answered);
        }
        let (t, _) = hour();
        assert_eq!((t[0].calls as usize, t[0].p50_ms), (MOST_KEPT, (10 + MOST_KEPT / 2 - 1) as u32));
    }

    #[test]
    fn pack_upload_deadline_elapsed_counts_as_timed_out() {
        assert_eq!(outcome_of(&anyhow::anyhow!("pack upload deadline elapsed")), Outcome::TimedOut);
        assert_eq!(outcome_of(&anyhow::anyhow!("deadline elapsed")), Outcome::TimedOut);
    }
}
