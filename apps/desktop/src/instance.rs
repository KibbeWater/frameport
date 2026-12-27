//! One app per user. A second launch asks the first to show its window.

use async_trait::async_trait;
use frameport_core::{
    Error, ErrorCode, Result,
    api::{Request, WatchRequest, WatchSnapshot},
};
use frameport_ipc::{Client, Handler, InstanceLock, Layout, Server, WatchEvents};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

pub enum Claim {
    First(Server),
    /// Another copy runs. It was asked to come forward if wanted.
    Taken,
}

/// The app's own endpoint, apart from the service's.
fn layout(service: &Layout) -> Result<Layout> {
    Layout::at(service.run().join("desktop"))
}

pub async fn claim(service: &Layout, bring_forward: bool) -> Result<Claim> {
    let layout = layout(service)?;
    match InstanceLock::acquire(&layout).await {
        Ok(lock) => return Ok(Claim::First(Server::bind(&lock)?)),
        Err(e) if e.code == ErrorCode::InvalidState => {}
        Err(e) => return Err(e),
    }
    if bring_forward {
        // The first copy may hold the lock but not listen yet.
        let mut result = show(&layout).await;
        for _ in 0..20 {
            if result.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            result = show(&layout).await;
        }
        result?;
    }
    Ok(Claim::Taken)
}

async fn show(layout: &Layout) -> Result<()> {
    Client::connect(layout).await?.call::<Value>(Request::Status).await.map(drop)
}

/// Any call means "show the window".
struct Forward<F>(F);

#[async_trait]
impl<F: Fn() + Send + Sync + 'static> Handler for Forward<F> {
    async fn call(&self, _: Request) -> Result<Value> {
        (self.0)();
        Ok(Value::Null)
    }
    async fn watch(&self, _: WatchRequest) -> Result<(WatchSnapshot, WatchEvents)> {
        Err(Error::invalid("The app has nothing to watch. Connect to the service."))
    }
}

pub async fn listen(server: Server, on_show: impl Fn() + Send + Sync + 'static) {
    server.run(Arc::new(Forward(on_show)), std::future::pending()).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    #[tokio::test]
    async fn a_second_launch_shows_the_first_and_a_hidden_one_does_not() {
        let dir = tempfile::tempdir().unwrap();
        let home = Layout::at(dir.path()).unwrap();
        let Claim::First(server) = claim(&home, true).await.unwrap() else { panic!() };
        let shown = Arc::new(AtomicU32::new(0));
        let count = shown.clone();
        let running = tokio::spawn(listen(server, move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(matches!(claim(&home, false).await.unwrap(), Claim::Taken));
        assert_eq!(shown.load(Ordering::SeqCst), 0);
        assert!(matches!(claim(&home, true).await.unwrap(), Claim::Taken));
        assert_eq!(shown.load(Ordering::SeqCst), 1);

        // It does not stand in for the service, and a crash frees the place.
        assert!(Client::connect(&home).await.is_err());
        running.abort();
        assert!(running.await.unwrap_err().is_cancelled());
        assert!(matches!(claim(&home, true).await.unwrap(), Claim::First(_)));
    }
}
