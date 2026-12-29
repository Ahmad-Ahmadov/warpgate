//! How much of one channel's output may be on its way to the client at once.
//!
//! Each channel has a budget of its own. A client that stops reading one channel stops that
//! channel's relay, which stops the target's channel, and nothing else.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Bytes of one channel's output that may be in flight between the target and the client
const CHANNEL_OUTPUT_BUDGET: usize = 256 * 1024;
/// What a smaller chunk is counted as, so that many of them cannot pile up
const MIN_CHUNK_COST: usize = 4 * 1024;

/// A chunk's share of its channel's budget, returned when dropped. It travels with the output
/// event, so whoever takes the event keeps it until the output has been passed on.
///
/// `None` for output that is not counted
pub type OutputPermit = Option<OwnedSemaphorePermit>;

pub struct OutputBudget(Arc<Semaphore>);

impl OutputBudget {
    pub fn for_channel() -> Self {
        Self(Arc::new(Semaphore::new(CHANNEL_OUTPUT_BUDGET)))
    }

    /// Waits until the channel has room for `len` more bytes. A chunk larger than the whole
    /// budget takes all of it
    pub async fn claim(&self, len: usize) -> OutputPermit {
        let cost = len.clamp(MIN_CHUNK_COST, CHANNEL_OUTPUT_BUDGET);
        // The semaphore is never closed
        self.0.clone().acquire_many_owned(cost as u32).await.ok()
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::time::timeout;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_spent_budget_holds_back_its_own_channel_only() {
        let stalled = OutputBudget::for_channel();
        let other = OutputBudget::for_channel();

        let held = stalled.claim(usize::MAX).await;
        assert!(held.is_some());
        assert!(
            timeout(Duration::from_secs(1), stalled.claim(1))
                .await
                .is_err()
        );
        assert!(other.claim(1).await.is_some());

        drop(held);
        assert!(stalled.claim(1).await.is_some());
    }
}
