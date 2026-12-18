//! Hooks for running the cluster inside a deterministic simulation.
//!
//! A simulation runs every node on the single thread of a current thread tokio runtime with
//! paused time. While one is active on a thread, [`wall_now`] derives the wall clock from tokio's
//! virtual clock, [`random`] draws from the simulation's seed, and
//! [`crate::task::spawn_blocking_in_current_span`] runs closures as ordinary tasks on that thread
//! instead of on the blocking pool. A run then only depends on the simulation's seed.
//!
//! Outside a simulation, and always in release builds, these are the real clock, the thread's
//! random generator and the real blocking pool.

use std::marker::PhantomData;

use jiff::Timestamp;
use rand::distr::{Distribution, StandardUniform};

#[cfg(debug_assertions)]
thread_local! {
    /// The virtual instant the simulation started at, and the wall clock time it stands for.
    static CLOCK: std::cell::Cell<Option<(tokio::time::Instant, Timestamp)>> =
        const { std::cell::Cell::new(None) };
    static RNG: std::cell::RefCell<Option<rand::rngs::StdRng>> =
        const { std::cell::RefCell::new(None) };
}

/// Ends the simulation on this thread when dropped.
#[must_use]
pub struct SimGuard {
    // the simulation belongs to the thread that entered it
    _not_send: PhantomData<*const ()>,
}

impl Drop for SimGuard {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        {
            CLOCK.set(None);
            RNG.set(None);
        }
    }
}

/// Start simulating on this thread, with the wall clock reading `start` now, and random values
/// drawn from `seed`.
///
/// Must be called from inside a current thread runtime whose clock is paused.
#[cfg(debug_assertions)]
pub fn enter(start: Timestamp, seed: u64) -> SimGuard {
    use rand::SeedableRng;
    CLOCK.set(Some((tokio::time::Instant::now(), start)));
    RNG.set(Some(rand::rngs::StdRng::seed_from_u64(seed)));
    SimGuard {
        _not_send: PhantomData,
    }
}

/// Whether this thread is running a simulation.
pub fn is_active() -> bool {
    #[cfg(debug_assertions)]
    return CLOCK.get().is_some();
    #[cfg(not(debug_assertions))]
    false
}

/// The wall clock, or the simulated one inside a simulation.
#[allow(clippy::disallowed_methods)]
pub fn wall_now() -> Timestamp {
    #[cfg(debug_assertions)]
    if let Some((started, start)) = CLOCK.get() {
        return start
            .checked_add(started.elapsed())
            .expect("simulated time out of range");
    }
    Timestamp::now()
}

/// A random value, drawn from the simulation's seed inside a simulation.
pub fn random<T>() -> T
where
    StandardUniform: Distribution<T>,
{
    #[cfg(debug_assertions)]
    if let Some(value) = RNG.with_borrow_mut(|rng| {
        rng.as_mut()
            .map(|rng| <rand::rngs::StdRng as rand::RngExt>::random(rng))
    }) {
        return value;
    }
    rand::random()
}
