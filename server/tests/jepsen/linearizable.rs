//! A linearizability checker for a single register with read, write and compare and set.
//!
//! This is a depth first search over linearization orders in the style of Wing and Gong (as used
//! by Knossos and Porcupine), with memoization of (linearized ops, register value). An operation
//! may be linearized next only if it was invoked before every other pending operation that must
//! be linearized had completed.
//!
//! Operations whose outcome is unknown (timeouts, crashes) may take effect at any point after
//! their invocation, or never. Reads with unknown outcomes carry no information and are dropped
//! before checking.

use std::collections::HashSet;

pub(crate) type Value = Option<u64>;

#[derive(Debug, Clone)]
pub(crate) enum Op {
    Read(Value),
    Write(u64),
    CasOk {
        expected: Value,
        new: u64,
    },
    CasFail {
        expected: Value,
    },
    /// A write or compare and set that may or may not have happened.
    MaybeWrite {
        expected: Option<Value>,
        new: u64,
    },
}

// `process` is only read through Debug, in failure reports
#[allow(dead_code)]
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    pub(crate) invoke: u64,
    /// None if the outcome is unknown
    pub(crate) complete: Option<u64>,
    pub(crate) op: Op,
    pub(crate) process: usize,
}

pub(crate) enum Verdict {
    Linearizable,
    NotLinearizable(String),
    /// The search budget ran out.
    Unknown,
}

const BUDGET: usize = 5_000_000;

/// Stands in for every value that was written but never read. No read or successful
/// compare and set can ask for it, so which of those writes happened does not matter, only that
/// one did.
const GHOST: Value = Some(0);

pub(crate) fn check(history: Vec<Entry>) -> Verdict {
    let observed: HashSet<u64> = history
        .iter()
        .filter_map(|e| match e.op {
            Op::Read(Some(v)) => Some(v),
            _ => None,
        })
        .collect();
    // unknown blind writes nobody read are interchangeable, so they are only counted
    let mut ghosts = vec![];
    let mut ops = vec![];
    for mut e in history {
        if let Op::MaybeWrite { expected, new } = e.op
            && !observed.contains(&new)
        {
            if expected.is_none() {
                ghosts.push(e.invoke);
                continue;
            }
            e.op = Op::MaybeWrite {
                expected,
                new: GHOST.unwrap(),
            };
        }
        ops.push(e);
    }
    ops.sort_by_key(|e| e.invoke);
    ghosts.sort();
    let required: Vec<bool> = ops
        .iter()
        .map(|e| !matches!(e.op, Op::MaybeWrite { .. }))
        .collect();
    let mut search = Search {
        history: &ops,
        required: &required,
        ghosts: &ghosts,
        seen: HashSet::new(),
        steps: 0,
        deepest: (0, vec![]),
    };
    let mut done = vec![false; ops.len()];
    let mut path = vec![];
    match search.dfs(None, 0, &mut done, &mut path) {
        Some(true) => Verdict::Linearizable,
        Some(false) => Verdict::NotLinearizable(search.explain()),
        None => Verdict::Unknown,
    }
}

/// Marks a ghost write in a search path.
const GHOST_STEP: usize = usize::MAX;

struct Search<'a> {
    history: &'a [Entry],
    required: &'a [bool],
    /// invocation times of the counted ghost writes, sorted
    ghosts: &'a [u64],
    seen: HashSet<(Vec<u64>, Value, usize)>,
    steps: usize,
    /// The longest prefix of required ops linearized, for the failure report.
    deepest: (usize, Vec<usize>),
}

impl Search<'_> {
    /// The earliest completion among pending required ops. Nothing invoked after it can be
    /// linearized before it. Ops are sorted by invocation, so the scan stops early.
    fn horizon(&self, done: &[bool]) -> Option<u64> {
        let mut horizon = None::<u64>;
        for (i, e) in self.history.iter().enumerate() {
            if horizon.is_some_and(|h| e.invoke >= h) {
                break;
            }
            if !done[i] && self.required[i] {
                horizon = Some(horizon.map_or(e.complete.unwrap(), |h| h.min(e.complete.unwrap())));
            }
        }
        horizon
    }

    /// Some(true) if the remaining ops can be linearized from `state`, None if out of budget.
    fn dfs(
        &mut self,
        state: Value,
        ghosts_used: usize,
        done: &mut [bool],
        path: &mut Vec<usize>,
    ) -> Option<bool> {
        self.steps += 1;
        if self.steps > BUDGET {
            return None;
        }
        let Some(horizon) = self.horizon(done) else {
            return Some(true);
        };
        let linearized = path
            .iter()
            .filter(|&&i| i != GHOST_STEP && self.required[i])
            .count();
        if linearized > self.deepest.0 || self.deepest.1.is_empty() {
            self.deepest = (linearized, path.clone());
        }
        let ghosts_available = self.ghosts.partition_point(|&t| t < horizon);
        if ghosts_used < ghosts_available
            && state != GHOST
            && self.seen.insert((bits(done), GHOST, ghosts_used + 1))
        {
            path.push(GHOST_STEP);
            if self.dfs(GHOST, ghosts_used + 1, done, path)? {
                return Some(true);
            }
            path.pop();
        }
        for i in 0..done.len() {
            if self.history[i].invoke >= horizon {
                break;
            }
            if done[i] {
                continue;
            }
            let Some(next) = step(state, &self.history[i].op) else {
                continue;
            };
            done[i] = true;
            if self.seen.insert((bits(done), next, ghosts_used)) {
                path.push(i);
                if self.dfs(next, ghosts_used, done, path)? {
                    return Some(true);
                }
                path.pop();
            }
            done[i] = false;
        }
        Some(false)
    }

    fn explain(&self) -> String {
        let (_, path) = &self.deepest;
        let mut state = None;
        let mut out = String::from("longest linearizable prefix:\n");
        for &i in path {
            if i == GHOST_STEP {
                state = GHOST;
                out += "  (an unknown write whose value nobody read)\n";
                continue;
            }
            state = step(state, &self.history[i].op).unwrap();
            out += &format!("  {:?} -> {state:?}\n", self.history[i]);
        }
        let mut done = vec![false; self.history.len()];
        for &i in path.iter().filter(|&&i| i != GHOST_STEP) {
            done[i] = true;
        }
        let horizon = self.horizon(&done).unwrap_or(u64::MAX);
        out += "none of these can come next:\n";
        for (i, e) in self.history.iter().enumerate() {
            if !done[i] && e.invoke < horizon {
                out += &format!("  {e:?}\n");
            }
        }
        out
    }
}

/// Apply `op` to the register, or None if its observed result is impossible in `state`.
fn step(state: Value, op: &Op) -> Option<Value> {
    match *op {
        Op::Read(v) => (v == state).then_some(state),
        Op::Write(v) => Some(Some(v)),
        Op::CasOk { expected, new } => (expected == state).then_some(Some(new)),
        Op::CasFail { expected } => (expected != state).then_some(state),
        Op::MaybeWrite { expected, new } => {
            expected.is_none_or(|e| e == state).then_some(Some(new))
        }
    }
}

fn bits(done: &[bool]) -> Vec<u64> {
    let mut out = vec![0u64; done.len().div_ceil(64)];
    for (i, &d) in done.iter().enumerate() {
        if d {
            out[i / 64] |= 1 << (i % 64);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(invoke: u64, complete: u64, op: Op) -> Entry {
        Entry {
            invoke,
            complete: Some(complete),
            op,
            process: 0,
        }
    }

    #[test]
    fn concurrent_ops_may_reorder() {
        let h = vec![
            e(0, 10, Op::Write(1)),
            e(1, 5, Op::Read(Some(1))),
            e(2, 3, Op::Read(None)),
        ];
        assert!(matches!(check(h), Verdict::Linearizable));
    }

    #[test]
    fn stale_read_is_caught() {
        let h = vec![
            e(0, 1, Op::Write(1)),
            e(2, 3, Op::Write(2)),
            e(4, 5, Op::Read(Some(1))),
        ];
        assert!(matches!(check(h), Verdict::NotLinearizable(_)));
    }

    #[test]
    fn unknown_writes_may_land_late_or_never() {
        let mut h = vec![
            e(0, 1, Op::Write(1)),
            Entry {
                invoke: 2,
                complete: None,
                op: Op::MaybeWrite {
                    expected: None,
                    new: 2,
                },
                process: 1,
            },
            e(3, 4, Op::Read(Some(1))),
            e(10, 11, Op::Read(Some(2))),
        ];
        assert!(matches!(check(h.clone()), Verdict::Linearizable));
        h.push(e(12, 13, Op::Read(Some(1))));
        assert!(matches!(check(h), Verdict::NotLinearizable(_)));
    }

    #[test]
    fn unread_unknown_writes_can_explain_a_failed_cas() {
        let unknown = |invoke, new| Entry {
            invoke,
            complete: None,
            op: Op::MaybeWrite {
                expected: None,
                new,
            },
            process: 1,
        };
        let mut h = vec![
            e(0, 1, Op::Write(1)),
            unknown(2, 2),
            e(3, 4, Op::CasFail { expected: Some(1) }),
        ];
        assert!(matches!(check(h.clone()), Verdict::Linearizable));
        // but one unknown write cannot explain two changes away from 1
        h.push(e(5, 6, Op::Write(1)));
        h.push(e(7, 8, Op::CasFail { expected: Some(1) }));
        assert!(matches!(check(h.clone()), Verdict::NotLinearizable(_)));
        h.push(unknown(2, 3));
        assert!(matches!(check(h), Verdict::Linearizable));
    }

    #[test]
    fn failed_cas_needs_a_different_value() {
        let h = vec![
            e(0, 1, Op::Write(1)),
            e(2, 3, Op::CasFail { expected: Some(1) }),
        ];
        assert!(matches!(check(h), Verdict::NotLinearizable(_)));
    }
}
