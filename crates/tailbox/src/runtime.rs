//! The background tokio runtime (ADR 0003).

use std::io;
use tokio::runtime::{Builder, Handle, Runtime};

/// Owns the multi-thread tokio runtime that runs the effect runner and async setup calls.
#[derive(Debug)]
pub struct AppRuntime {
    rt: Runtime,
}

impl AppRuntime {
    /// Start a runtime with two worker threads (the app is IO bound and light), with the IO
    /// and time drivers the sync engine needs.
    pub fn start() -> io::Result<Self> {
        let rt = Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("tailbox-rt")
            .enable_all()
            .build()?;
        Ok(Self { rt })
    }

    /// A handle for spawning tasks from any thread.
    pub fn handle(&self) -> Handle {
        self.rt.handle().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spawned_tasks_run_on_the_runtime() {
        let rt = AppRuntime::start().unwrap();
        let (tx, rx) = async_channel::bounded(1);
        rt.handle().spawn(async move {
            tx.send(7).await.unwrap();
        });
        assert_eq!(rx.recv_blocking().unwrap(), 7);
    }
}
