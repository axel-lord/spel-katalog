//! Run a future in a fresh thread.

use ::core::time::Duration;
use ::std::{io, sync::Arc, thread};

use ::smol::{Timer, block_on, future::FutureExt};

/// Use given async closure to produce a future to run in a
/// spawned thread.
///
/// The returned future will receive the output of the produced
/// future should it finish, and `None` the future is somehow dropped
/// before finishing.
///
/// The spawned thread will be stopped when the returned future is dropped.
///
/// # Errors
/// If thread spawning fails.
#[expect(clippy::missing_panics_doc, reason = "panic is not related to usage")]
pub fn enthread<T: 'static + Send>(
    name: impl Into<String>,
    future: impl 'static + Send + AsyncFnOnce() -> T,
) -> io::Result<impl 'static + Send + Future<Output = Option<T>>> {
    let task = Arc::new(::smol::lock::Mutex::new(None));
    let lock = Arc::clone(&task);
    let mut guard = task.try_lock_arc().expect("lock should be unlocked");
    thread::Builder::new().name(name.into()).spawn(move || {
        *guard = block_on(async { Some(future().await) }.or(async {
            loop {
                Timer::after(Duration::from_millis(50)).await;
                // Our guard is the only reference.
                if Arc::strong_count(&task) < 2 {
                    break None;
                }
            }
        }));
    })?;

    Ok(async move { lock.lock_arc().await.take() })
}
