//! Background operation transport, independent of the desktop rendering framework.

use std::sync::{Arc, atomic::AtomicBool, mpsc};
use std::thread::JoinHandle;

pub(crate) struct Worker<T, E> {
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) receiver: mpsc::Receiver<Result<T, String>>,
    pub(crate) events: Option<mpsc::Receiver<E>>,
    pub(crate) thread: Option<JoinHandle<()>>,
    pub(crate) label: &'static str,
}

impl<T: Send + 'static, E> Worker<T, E> {
    pub(crate) fn spawn<F>(label: &'static str, operation: F) -> Self
    where
        F: FnOnce(Arc<AtomicBool>) -> anyhow::Result<T> + Send + 'static,
    {
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let (sender, receiver) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let result = operation(worker_cancel)
                .map_err(|error| studio_core::diagnostics::error_chain(&error));
            // A closed receiver does not change the durable operation's result.
            let _ = sender.send(result);
        });
        Self {
            cancel,
            receiver,
            events: None,
            thread: Some(thread),
            label,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Worker;
    use std::sync::{atomic::Ordering, mpsc};

    #[test]
    fn operation_reports_result_and_error_chain() {
        let mut worker = Worker::<u32, ()>::spawn("test", |_| Ok(42));
        assert_eq!(worker.receiver.recv().unwrap().unwrap(), 42);
        worker.thread.take().unwrap().join().unwrap();

        let mut worker =
            Worker::<(), ()>::spawn("test", |_| Err(anyhow::anyhow!("inner").context("outer")));
        assert_eq!(worker.receiver.recv().unwrap().unwrap_err(), "outer: inner");
        worker.thread.take().unwrap().join().unwrap();
    }

    #[test]
    fn worker_suppresses_sensitive_nested_causes() {
        let mut worker = Worker::<(), ()>::spawn("test", |_| {
            Err(anyhow::anyhow!("token=fixture-value").context("outer"))
        });
        assert_eq!(worker.receiver.recv().unwrap().unwrap_err(), "<redacted>");
        worker.thread.take().unwrap().join().unwrap();
    }

    #[test]
    fn cancellation_is_shared_with_the_operation() {
        let (started, wait) = mpsc::channel();
        let (release, go) = mpsc::channel();
        let mut worker = Worker::<bool, ()>::spawn("test", move |cancel| {
            started.send(())?;
            go.recv()?;
            Ok(cancel.load(Ordering::Acquire))
        });
        wait.recv().unwrap();
        worker.cancel.store(true, Ordering::Release);
        release.send(()).unwrap();
        assert!(worker.receiver.recv().unwrap().unwrap());
        worker.thread.take().unwrap().join().unwrap();
    }
}
