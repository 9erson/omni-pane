//! Cooperative limits for a running job: cancellation and budgets.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A shared, one-way cancellation flag. Clones observe the same flag.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }

    /// The raw flag, for existing seams that take an `Arc<AtomicBool>`.
    pub fn flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }
}

/// Optional ceilings for one job. `None` means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Budget {
    pub max_duration: Option<Duration>,
    pub max_output_bytes: Option<u64>,
    pub max_items: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BudgetExceeded {
    Duration(Duration),
    OutputBytes(u64),
    Items(usize),
}

impl fmt::Display for BudgetExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Duration(limit) => write!(f, "Exceeded the {} s time limit", limit.as_secs()),
            Self::OutputBytes(limit) => write!(f, "Exceeded the {limit}-byte output limit"),
            Self::Items(limit) => write!(f, "Exceeded the {limit}-item limit"),
        }
    }
}

type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

/// Enforces a [`Budget`] from the moment it is created.
pub struct BudgetGuard {
    budget: Budget,
    elapsed: Clock,
    used: Mutex<Used>,
}

#[derive(Default)]
struct Used {
    bytes: u64,
    items: usize,
}

impl BudgetGuard {
    pub fn start(budget: Budget) -> Self {
        let started = Instant::now();
        Self::with_clock(budget, move || started.elapsed())
    }

    /// `elapsed` reports the time since the job started, so tests never sleep.
    pub fn with_clock(
        budget: Budget,
        elapsed: impl Fn() -> Duration + Send + Sync + 'static,
    ) -> Self {
        Self {
            budget,
            elapsed: Arc::new(elapsed),
            used: Mutex::default(),
        }
    }

    fn used(&self) -> MutexGuard<'_, Used> {
        self.used.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The budget this guard enforces. Runners route on it: a time budget
    /// keeps items serial (elapsed accounting assumes one item at a time).
    pub fn budget(&self) -> Budget {
        self.budget
    }

    pub fn check_time(&self) -> Result<(), BudgetExceeded> {
        match self.budget.max_duration {
            Some(limit) if (self.elapsed)() > limit => Err(BudgetExceeded::Duration(limit)),
            _ => Ok(()),
        }
    }

    /// Time left, for bounding a child process. `None` means unlimited.
    pub fn remaining_time(&self) -> Option<Duration> {
        self.budget
            .max_duration
            .map(|limit| limit.saturating_sub((self.elapsed)()))
    }

    /// Output bytes left. `None` means unlimited.
    pub fn remaining_bytes(&self) -> Option<u64> {
        self.budget
            .max_output_bytes
            .map(|limit| limit.saturating_sub(self.used().bytes))
    }

    /// Reserve `count` output bytes. A refused reservation is not counted.
    pub fn add_bytes(&self, count: u64) -> Result<(), BudgetExceeded> {
        let mut used = self.used();
        let total = used.bytes.saturating_add(count);
        match self.budget.max_output_bytes {
            Some(limit) if total > limit => Err(BudgetExceeded::OutputBytes(limit)),
            _ => {
                used.bytes = total;
                Ok(())
            }
        }
    }

    /// Admit one more item, also refusing once time has run out.
    pub fn add_item(&self) -> Result<(), BudgetExceeded> {
        self.check_time()?;
        let mut used = self.used();
        match self.budget.max_items {
            Some(limit) if used.items >= limit => Err(BudgetExceeded::Items(limit)),
            _ => {
                used.items += 1;
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    #[test]
    fn cancelling_one_clone_cancels_them_all() {
        let token = CancelToken::new();
        let (clone, flag) = (token.clone(), token.flag());
        assert!(!clone.is_cancelled());
        token.cancel();
        assert!(clone.is_cancelled());
        assert!(flag.load(Ordering::Relaxed));
    }

    #[test]
    fn budget_enforces_time_bytes_and_items_on_an_injected_clock() {
        let now = Arc::new(AtomicU64::new(0));
        let clock = now.clone();
        let guard = BudgetGuard::with_clock(
            Budget {
                max_duration: Some(Duration::from_secs(10)),
                max_output_bytes: Some(100),
                max_items: Some(2),
            },
            move || Duration::from_secs(clock.load(Ordering::Relaxed)),
        );
        assert_eq!(guard.add_item(), Ok(()));
        assert_eq!(guard.add_item(), Ok(()));
        assert_eq!(guard.add_item(), Err(BudgetExceeded::Items(2)));

        assert_eq!(guard.add_bytes(60), Ok(()));
        assert_eq!(guard.add_bytes(41), Err(BudgetExceeded::OutputBytes(100)));
        assert_eq!(guard.remaining_bytes(), Some(40));
        assert_eq!(guard.add_bytes(40), Ok(()));

        now.store(4, Ordering::Relaxed);
        assert_eq!(guard.remaining_time(), Some(Duration::from_secs(6)));
        assert_eq!(guard.check_time(), Ok(()));
        now.store(11, Ordering::Relaxed);
        assert_eq!(guard.remaining_time(), Some(Duration::ZERO));
        assert_eq!(
            guard.check_time(),
            Err(BudgetExceeded::Duration(Duration::from_secs(10)))
        );
    }

    #[test]
    fn default_budget_is_unlimited() {
        let guard = BudgetGuard::with_clock(Budget::default(), || Duration::MAX);
        assert_eq!(guard.add_bytes(u64::MAX), Ok(()));
        assert_eq!(guard.add_item(), Ok(()));
        assert_eq!(guard.remaining_time(), None);
        assert_eq!(guard.remaining_bytes(), None);
    }
}
