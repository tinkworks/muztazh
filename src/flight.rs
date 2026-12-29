//! One piece of work for everyone who asks for the same thing at the same time.
//!
//! The work runs in a task of its own, so it goes on when the client that started it hangs up, and all who wait get
//! its result, a failure too: a hundred clients never ask a broken upstream a hundred times in a row.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::watch;

use crate::fail::Fail;

type Answer<T> = Option<Result<T, Fail>>;
type Waiting<T> = Arc<Mutex<HashMap<String, watch::Receiver<Answer<T>>>>>;

pub(crate) struct Flights<T> {
    waiting: Waiting<T>,
}

/// Takes the key out when the work ends, also when it panics.
struct Landed<T> {
    waiting: Waiting<T>,
    key: String,
}

impl<T> Drop for Landed<T> {
    fn drop(&mut self) {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner).remove(&self.key);
    }
}

impl<T: Clone + Send + Sync + 'static> Flights<T> {
    pub(crate) fn new() -> Flights<T> {
        Flights { waiting: Arc::default() }
    }

    /// The result of `work`, or of the work already under way for `key`.
    pub(crate) async fn run<F>(&self, key: &str, work: F) -> Result<T, Fail>
    where
        F: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        let mut answer = {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(answer) = waiting.get(key) {
                answer.clone()
            } else {
                let (tell, answer) = watch::channel(None);
                waiting.insert(key.to_owned(), answer.clone());
                let landed = Landed { waiting: Arc::clone(&self.waiting), key: key.to_owned() };
                tokio::spawn(async move {
                    let result = work.await;
                    // The key goes first: who comes after this starts anew, and finds what was kept.
                    drop(landed);
                    let _ = tell.send(Some(result));
                });
                answer
            }
        };
        let result = match answer.wait_for(Option::is_some).await {
            Ok(result) => result.clone(),
            Err(_) => None,
        };
        result.unwrap_or_else(|| Err(Fail::Internal("the fetch stopped without a result".to_owned())))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tokio::sync::Semaphore;

    use super::*;

    #[tokio::test]
    async fn all_who_ask_at_once_share_one_run_and_its_failure() {
        let flights = Arc::new(Flights::<u32>::new());
        let (runs, gate) = (Arc::new(AtomicUsize::new(0)), Arc::new(Semaphore::new(0)));
        let ask = || {
            let (flights, runs, gate) = (Arc::clone(&flights), Arc::clone(&runs), Arc::clone(&gate));
            async move {
                flights
                    .run("a", async move {
                        runs.fetch_add(1, Ordering::SeqCst);
                        let _open = gate.acquire().await;
                        Err(Fail::Missing)
                    })
                    .await
            }
        };
        let open = async {
            tokio::task::yield_now().await;
            gate.add_permits(1);
        };
        let (a, b, c, ()) = tokio::join!(ask(), ask(), ask(), open);
        assert_eq!([a, b, c], [Err(Fail::Missing), Err(Fail::Missing), Err(Fail::Missing)]);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
        assert_eq!(flights.run("a", async { Ok(7) }).await, Ok(7), "a later one runs again");
    }

    #[tokio::test]
    async fn a_panic_is_an_answer_and_frees_the_key() {
        let flights = Flights::<u32>::new();
        assert!(matches!(flights.run("a", async { panic!("on purpose") }).await, Err(Fail::Internal(_))));
        assert_eq!(flights.run("a", async { Ok(1) }).await, Ok(1));
    }

    #[tokio::test]
    async fn the_work_goes_on_when_the_one_who_started_it_leaves() {
        let flights = Arc::new(Flights::<u32>::new());
        let gate = Arc::new(Semaphore::new(0));
        let work = {
            let gate = Arc::clone(&gate);
            async move {
                let _open = gate.acquire().await;
                Ok(1)
            }
        };
        assert!(tokio::time::timeout(std::time::Duration::ZERO, flights.run("a", work)).await.is_err());
        // Had the first's work ended with its caller, the second's own would run, and fail.
        let open = async { gate.add_permits(1) };
        let (second, ()) = tokio::join!(flights.run("a", async { Err(Fail::Missing) }), open);
        assert_eq!(second, Ok(1));
    }
}
