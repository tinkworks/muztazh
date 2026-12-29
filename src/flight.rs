//! One piece of work for everyone who asks for the same thing at the same time.
//!
//! The work runs in a task of its own, so it goes on when the client that started it hangs up, and all who wait get
//! its result, a failure too: a hundred clients never ask a broken upstream a hundred times in a row.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::timeout;

use crate::arrival::{Arrival, Arriving, Tell};
use crate::fail::Fail;

/// How long a file is waited for before it is sent on while it arrives. A small one is whole by then, and if it is wrong
/// the answer can still say so.
const SOON: Duration = Duration::from_secs(2);

type Answer<T> = Option<Result<T, Fail>>;
type Waiting<T> = Arc<Mutex<HashMap<String, Flight<T>>>>;

struct Flight<T> {
    answer: watch::Receiver<Answer<T>>,
    arrival: watch::Receiver<Option<Arrival>>,
}

impl<T> Clone for Flight<T> {
    fn clone(&self) -> Flight<T> {
        Flight { answer: self.answer.clone(), arrival: self.arrival.clone() }
    }
}

/// What a flight for a file brings.
pub(crate) enum Landing<T> {
    Done(T),
    /// The work goes on, and the file can be sent while it does.
    Arriving(Arriving),
}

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
    #[cfg(test)]
    pub(crate) async fn run<F>(&self, key: &str, work: F) -> Result<T, Fail>
    where
        F: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        self.join(key, |_| work).landed().await
    }

    /// The same for a file. If `whole` was asked for and it takes long, the file as it arrives.
    pub(crate) async fn file<F>(&self, key: &str, whole: bool, work: impl FnOnce(Tell) -> F) -> Result<Landing<T>, Fail>
    where
        F: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        let mut flight = self.join(key, work);
        if whole && timeout(SOON, flight.answer.wait_for(Option::is_some)).await.is_err() {
            let Flight { answer, arrival } = &mut flight;
            let arrival = tokio::select! {
                biased;
                _ = answer.wait_for(Option::is_some) => None,
                // One that ended without being kept is the first try's.
                Ok(arrival) = arrival.wait_for(|a| a.as_ref().is_some_and(Arrival::goes_on)) => arrival.clone(),
            };
            if let Some(arrival) = arrival
                && let Some(arriving) = arrival.open().await?
            {
                return Ok(Landing::Arriving(arriving));
            }
        }
        flight.landed().await.map(Landing::Done)
    }

    fn join<F>(&self, key: &str, work: impl FnOnce(Tell) -> F) -> Flight<T>
    where
        F: Future<Output = Result<T, Fail>> + Send + 'static,
    {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(flight) = waiting.get(key) {
            return flight.clone();
        }
        let ((tell, answer), (tell_arrival, arrival)) = (watch::channel(None), watch::channel(None));
        let flight = Flight { answer, arrival };
        waiting.insert(key.to_owned(), flight.clone());
        let landed = Landed { waiting: Arc::clone(&self.waiting), key: key.to_owned() };
        let work = work(tell_arrival);
        tokio::spawn(async move {
            let result = work.await;
            // The key goes first: who comes after this starts anew, and finds what was kept.
            drop(landed);
            let _ = tell.send(Some(result));
        });
        flight
    }
}

impl<T: Clone> Flight<T> {
    async fn landed(mut self) -> Result<T, Fail> {
        let result = match self.answer.wait_for(Option::is_some).await {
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
