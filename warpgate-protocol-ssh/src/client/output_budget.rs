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

/// The longest text passed on with a target's exit signal
const MAX_EXIT_TEXT: usize = 1024;

/// Which of the target's messages about how a channel ends were passed on. Each is passed on
/// once: unlike output they take nothing from the budget, so a target that repeats one to a
/// client that is not reading would otherwise fill the gateway's memory
#[derive(Default)]
pub struct Ending {
    eof: bool,
    exit_status: bool,
    exit_signal: bool,
}

impl Ending {
    /// `true` the first time
    pub const fn eof(&mut self) -> bool {
        !std::mem::replace(&mut self.eof, true)
    }

    /// `true` the first time
    pub const fn exit_status(&mut self) -> bool {
        !std::mem::replace(&mut self.exit_status, true)
    }

    /// `true` the first time
    pub const fn exit_signal(&mut self) -> bool {
        !std::mem::replace(&mut self.exit_signal, true)
    }
}

/// An exit signal's text, cut to a length worth passing on
pub fn clip_exit_text(mut text: String) -> String {
    text.truncate(text.floor_char_boundary(MAX_EXIT_TEXT));
    text
}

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

    #[test]
    fn a_target_ends_a_channel_once_and_briefly() {
        let mut ending = Ending::default();
        assert!(ending.eof() && ending.exit_status() && ending.exit_signal());
        assert!(!(ending.eof() || ending.exit_status() || ending.exit_signal()));
        assert_eq!(clip_exit_text("\u{259}".repeat(2000)).len(), MAX_EXIT_TEXT);
    }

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
