//! A runtime-free way to run several futures at once.
//!
//! The provider fans a history batch out into message fetches, and C04 requires that work to
//! be concurrent but bounded. Rather than depend on a runtime, this polls a set of boxed
//! futures with the caller's own `Context`; the [`crate::semaphore::Semaphore`] inside each
//! task is what caps how many actually make progress.

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};

type Boxed<T> = Pin<Box<dyn Future<Output = T> + Send>>;

pub(crate) struct JoinAll<T> {
    tasks: Vec<Option<Boxed<T>>>,
    outputs: Vec<Option<T>>,
}

impl<T: Unpin> Future for JoinAll<T> {
    type Output = Vec<T>;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Vec<T>> {
        let me = self.get_mut();
        for index in 0..me.tasks.len() {
            let finished = match me.tasks[index].as_mut() {
                None => continue,
                Some(task) => match task.as_mut().poll(cx) {
                    Poll::Ready(value) => Some(value),
                    Poll::Pending => None,
                },
            };
            if let Some(value) = finished {
                me.tasks[index] = None;
                me.outputs[index] = Some(value);
            }
        }
        if me.tasks.iter().all(|task| task.is_none()) {
            return Poll::Ready(
                me.outputs
                    .iter_mut()
                    .map(|slot| slot.take().expect("every task finished"))
                    .collect(),
            );
        }
        Poll::Pending
    }
}

/// Runs every future to completion, keeping the results in the order they were given.
pub(crate) fn join_all<F, T>(futures: Vec<F>) -> JoinAll<T>
where
    F: Future<Output = T> + Send + 'static,
    T: Unpin + Send + 'static,
{
    let count = futures.len();
    JoinAll {
        tasks: futures
            .into_iter()
            .map(|future| Some(Box::pin(future) as Boxed<T>))
            .collect(),
        outputs: (0..count).map(|_| None).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::join_all;
    use crate::testkit::block_on;
    use std::future::Ready;
    use std::pin::Pin;
    use std::task::{Context, Poll};

    #[test]
    fn results_come_back_in_input_order_whatever_order_the_tasks_finish() {
        let values = block_on(join_all(vec![
            std::future::ready(3usize),
            std::future::ready(1),
            std::future::ready(2),
        ]));
        assert_eq!(values, vec![3, 1, 2]);
    }

    #[test]
    fn an_empty_set_completes_without_polling_anything() {
        let empty: Vec<u8> = block_on(join_all(Vec::<Ready<u8>>::new()));
        assert!(empty.is_empty());
    }

    #[test]
    fn a_task_that_waits_is_polled_again_after_it_wakes() {
        // One counter, three tasks: each yields once before returning, so the join must
        // survive a Pending round without losing a result.
        let total = block_on(join_all(vec![
            counted(1),
            counted(2),
            counted(3),
        ]));
        assert_eq!(total, vec![1, 2, 3]);
    }

    async fn counted(value: u32) -> u32 {
        yield_once().await;
        value
    }

    fn yield_once() -> impl std::future::Future<Output = ()> {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::Waker;
        struct Yield {
            done: AtomicBool,
        }
        impl std::future::Future for Yield {
            type Output = ();
            fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
                if self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                    Poll::Ready(())
                } else {
                    let waker: &Waker = cx.waker();
                    waker.wake_by_ref();
                    Poll::Pending
                }
            }
        }
        Yield {
            done: AtomicBool::new(false),
        }
    }
}
