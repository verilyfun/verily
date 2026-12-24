//! The executor the app's unit tests run on.
//!
//! A test renders and drains work on one thread, as the browser and the
//! native guest do: the host polls queued tasks between frames. A global
//! thread pool would run a mutation's callback on a worker at the same time
//! the test renders the screen it writes, and a reactive value read while
//! another thread waits to write it panics as if the value were disposed.
//!
//! Every test thread owns its queue. [`settle`] polls whatever is ready on
//! the thread that renders, so a callback and the render never overlap.
//!
//! Each test thread owns its time, too. Waits end only when the test calls
//! [`advance`], and [`set_clock`] picks the time the phone shows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::VecDeque;
use std::future::Future;
use std::future::poll_fn;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::MutexGuard;
use std::sync::PoisonError;
use std::task::Context;
use std::task::Poll;
use std::task::Wake;
use std::task::Waker;
use std::time::Duration;
use std::time::SystemTime;

use leptoskit::query::install_clock;
use leptoskit::query::install_sleep;
use leptoskit::reactive::CustomExecutor;
use leptoskit::reactive::Executor;
use leptoskit::reactive::PinnedFuture;
use leptoskit::reactive::PinnedLocalFuture;

type Task = Pin<Box<dyn Future<Output = ()>>>;

/// Queued tasks and the slots woken since the last poll, per test thread.
#[derive(Default)]
struct Tasks {
	next: usize,
	pending: HashMap<usize, Task>,
	ready: Arc<Mutex<VecDeque<usize>>>,
}

impl Tasks {
	fn ready(&self) -> MutexGuard<'_, VecDeque<usize>> {
		self.ready.lock().unwrap_or_else(PoisonError::into_inner)
	}
}

impl Drop for Tasks {
	fn drop(&mut self) {
		// A test thread can exit with work still queued: a mutation that never
		// resolves, or a query's GC timer. Dropping those futures here would
		// run observer teardown after `leptoskit_reactive`'s own thread state has
		// been destroyed, which aborts the test process. This is a test
		// binary, so abandon the queued work instead.
		std::mem::forget(std::mem::take(&mut self.pending));
	}
}

/// What a test thread's clock shows, and who waits for its timers.
#[derive(Default)]
struct Time {
	/// The clock on the phone. The real one until a test sets it.
	shown: Option<Duration>,
	/// How long timers have run. They stop while a phone sleeps.
	running: Duration,
	waiting: Vec<(Duration, Waker)>,
}

thread_local! {
	static TASKS: RefCell<Tasks> = RefCell::new(Tasks::default());
	static TIME: RefCell<Time> = RefCell::new(Time::default());
}

fn since_epoch() -> Duration {
	TIME.with_borrow(|time| time.shown).unwrap_or_else(|| {
		SystemTime::now()
			.duration_since(SystemTime::UNIX_EPOCH)
			.unwrap()
	})
}

async fn wait(duration: Duration) {
	let end = TIME.with_borrow(|time| time.running + duration);
	poll_fn(|context| {
		TIME.with_borrow_mut(|time| {
			if time.running >= end {
				return Poll::Ready(());
			}
			time.waiting.push((end, context.waker().clone()));
			Poll::Pending
		})
	})
	.await;
}

/// Shows `at`, in milliseconds since the Unix epoch, on this thread's clock.
/// Timers don't notice, as when a phone slept until then.
pub(crate) fn set_clock(at: i64) {
	install();
	let at = Duration::from_millis(at.try_into().unwrap());
	TIME.with_borrow_mut(|time| time.shown = Some(at));
}

/// Lets `by` pass, ending every wait in it at its own time and in order.
/// [`set_clock`] has to come first.
pub(crate) fn advance(by: Duration) {
	settle();
	let end = TIME.with_borrow(|time| time.running + by);
	loop {
		let done = TIME.with_borrow_mut(|time| {
			let next = time.waiting.iter().map(|(at, _)| *at).min();
			let now = next.map_or(end, |next| next.min(end));
			*time.shown.as_mut().expect("the test sets the clock first") += now - time.running;
			time.running = now;
			for (_, waker) in time.waiting.extract_if(.., |(at, _)| *at <= now) {
				waker.wake();
			}
			now == end
		});
		settle();
		if done {
			return;
		}
	}
}

/// Marks one task ready from any thread; the task itself stays on its owner.
struct Signal {
	ready: Arc<Mutex<VecDeque<usize>>>,
	slot: usize,
}

impl Wake for Signal {
	fn wake(self: Arc<Self>) {
		self.wake_by_ref();
	}

	fn wake_by_ref(self: &Arc<Self>) {
		self.ready
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.push_back(self.slot);
	}
}

/// Queues tasks on the test thread that installed it.
struct Pool;

impl CustomExecutor for Pool {
	fn spawn(&self, task: PinnedFuture<()>) {
		self.spawn_local(task);
	}

	fn spawn_local(&self, task: PinnedLocalFuture<()>) {
		TASKS.with_borrow_mut(|tasks| {
			let slot = tasks.next;
			tasks.next += 1;
			tasks.pending.insert(slot, task);
			tasks.ready().push_back(slot);
		});
	}
}

/// Installs the process-wide test executor and clock. Work is queued on the
/// thread that spawns it, and polled by [`settle`] on that same thread.
pub(crate) fn install() {
	Executor::init_custom_executor(Pool);
	// Every test installs the same ones, so it doesn't matter who was first.
	let _ = install_clock(|| since_epoch().as_millis().try_into().unwrap());
	let _ = install_sleep(|duration| Box::pin(wait(duration)));
}

/// Polls every queued task that is ready on this thread, including work the
/// polls queue, until nothing is left to do.
pub(crate) fn settle() {
	loop {
		let Some(slot) = TASKS.with_borrow(|tasks| tasks.ready().pop_front()) else {
			return;
		};
		let Some(mut task) = TASKS.with_borrow_mut(|tasks| tasks.pending.remove(&slot)) else {
			continue;
		};
		let ready = TASKS.with_borrow(|tasks| Arc::clone(&tasks.ready));
		let waker = Waker::from(Arc::new(Signal { ready, slot }));
		let mut context = Context::from_waker(&waker);
		if task.as_mut().poll(&mut context).is_pending() {
			TASKS.with_borrow_mut(|tasks| tasks.pending.insert(slot, task));
		}
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;

	use leptoskit::reactive::Executor;

	use super::*;

	#[test]
	fn queued_work_runs_on_the_settling_thread() {
		install();
		let seen = Arc::new(Mutex::new(None));
		let task = Arc::clone(&seen);
		let here = std::thread::current().id();
		Executor::spawn(async move {
			*task.lock().unwrap() = Some(std::thread::current().id());
		});
		assert_eq!(*seen.lock().unwrap(), None, "work ran before settle");
		settle();
		assert_eq!(*seen.lock().unwrap(), Some(here));
	}

	#[test]
	fn waits_end_in_order_when_the_test_lets_time_pass() {
		set_clock(1_000);
		let seen = Arc::new(Mutex::new(Vec::new()));
		for seconds in [3, 1] {
			let seen = Arc::clone(&seen);
			Executor::spawn(async move {
				leptoskit::query::sleep(Duration::from_secs(seconds)).await;
				seen.lock().unwrap().push(leptoskit::query::now_ms());
			});
		}
		advance(Duration::from_millis(999));
		// A phone that sleeps shows the right time again before its timers do.
		set_clock(100_000);
		assert!(seen.lock().unwrap().is_empty());
		advance(Duration::from_secs(5));
		assert_eq!(*seen.lock().unwrap(), [100_001, 102_001]);
		assert_eq!(leptoskit::query::now_ms(), 105_000);
	}
}
