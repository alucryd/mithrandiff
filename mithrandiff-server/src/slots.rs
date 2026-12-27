//! Shares the request slots of a model server between everything that runs. The server
//! would queue the rest too, but in the order they arrive and while our timeout runs.
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use tokio::sync::oneshot;

struct Waiting {
    operation: usize,
    urgent: bool,
    turn: oneshot::Sender<Slot>,
}

#[derive(Default)]
struct State {
    /// Zero means no limit.
    limit: usize,
    /// Requests that run, by operation: a review, an index run or an answer.
    running: HashMap<usize, usize>,
    /// The oldest first.
    waiting: Vec<Waiting>,
}

#[derive(Default)]
pub(crate) struct Slots(Mutex<State>);

/// Frees the slot when dropped.
pub(crate) struct Slot {
    slots: Arc<Slots>,
    operation: usize,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut state = self.slots.0.lock().unwrap();
        if let Some(n) = state.running.get_mut(&self.operation) {
            *n -= 1;
            if *n == 0 {
                state.running.remove(&self.operation);
            }
        }
        drop(state);
        self.slots.grant();
    }
}

impl Slots {
    pub fn resize(self: &Arc<Self>, limit: usize) {
        self.0.lock().unwrap().limit = limit;
        self.grant();
    }

    pub async fn take(self: &Arc<Self>, operation: usize, urgent: bool) -> Slot {
        let (turn, granted) = oneshot::channel();
        self.0.lock().unwrap().waiting.push(Waiting {
            operation,
            urgent,
            turn,
        });
        self.grant();
        granted
            .await
            .expect("waiting requests are only removed with a slot")
    }

    /// Hand out free slots: first to urgent requests, then to the operation that has
    /// the fewest. That divides them evenly, and leaves none unused.
    fn grant(self: &Arc<Self>) {
        loop {
            let mut state = self.0.lock().unwrap();
            state.waiting.retain(|w| !w.turn.is_closed());
            if state.limit != 0 && state.running.values().sum::<usize>() >= state.limit {
                return;
            }
            let has = |w: &Waiting| state.running.get(&w.operation).copied().unwrap_or(0);
            let next = state.waiting.iter().enumerate();
            let Some((next, _)) = next.min_by_key(|(_, w)| (!w.urgent, has(w))) else {
                return;
            };
            let Waiting {
                operation, turn, ..
            } = state.waiting.remove(next);
            *state.running.entry(operation).or_default() += 1;
            drop(state);
            let slots = self.clone();
            // If the request was cancelled just now, this drops the slot again.
            let _ = turn.send(Slot { slots, operation });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::FutureExt;

    #[tokio::test]
    async fn divides_slots_evenly_and_answers_first() {
        let slots = Arc::new(Slots::default());
        slots.resize(4);
        let take = |operation, urgent| {
            let slots = slots.clone();
            Box::pin(async move { slots.take(operation, urgent).await })
        };
        // Alone, an operation gets all of them.
        let mut first: Vec<_> = (0..4)
            .map(|_| take(1, false).now_or_never().unwrap())
            .collect();
        let mut more: Vec<_> = (0..2).map(|_| take(1, false)).collect();
        let mut others: Vec<_> = (0..3).map(|_| take(2, false)).collect();
        for waiting in more.iter_mut().chain(&mut others) {
            assert!(waiting.now_or_never().is_none());
        }
        // The other one came later, but has fewer.
        first.pop();
        let second = [(&mut others[0]).now_or_never().unwrap()];
        first.pop();
        let third = (&mut others[1]).now_or_never().unwrap();
        // Now both have two, so the oldest request is next, unless one is urgent.
        let mut answer = take(3, true);
        assert!((&mut answer).now_or_never().is_none());
        drop(third);
        let answer = answer.now_or_never().unwrap();
        // Requests that gave up take no slot.
        others.clear();
        drop(answer);
        let _fourth = (&mut more[0]).now_or_never().unwrap();
        assert!((&mut more[1]).now_or_never().is_none());
        slots.resize(5);
        let _fifth = (&mut more[1]).now_or_never().unwrap();
        drop((first, second));
    }
}
