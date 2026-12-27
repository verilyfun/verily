//! The order in which one App's requests are answered.

use std::time::Instant;

use leptoskit_db::Id;
use tokio::sync::Mutex;
use tokio::sync::MutexGuard;

use crate::schema::VerilyAppRow;

/// Far more than the Apps that send at the same moment. Two that share a queue
/// only wait for each other.
const QUEUES: usize = 256;

/// Lets requests that an App sends together run one after the other.
///
/// Each is answered in a serializable transaction, and of two that overlap one
/// has to start over, even when they are about different people: Postgres keeps
/// track of whole index pages, and rows stored at the same time share the last
/// one. Trying again isn't enough for a burst, because each new request
/// overtakes the ones that wait to try again. So a request waits here for its
/// turn, before its transaction begins and while it holds no connection.
///
/// This is an order and no guarantee. Other servers and everybody else's changes
/// don't queue here, so a transaction can still lose, and then runs again.
pub(super) struct Turns([Mutex<()>; QUEUES]);

impl Turns {
	pub(super) fn new() -> Self {
		Self(std::array::from_fn(|_| Mutex::new(())))
	}

	/// Waits until every request of this App that came before has had its turn,
	/// or has none to give at `end`. The turn lasts until the guard is dropped.
	pub(super) async fn next(
		&self,
		app: Id<VerilyAppRow>,
		end: Instant,
	) -> Option<MutexGuard<'_, ()>> {
		// The last bytes of an id are random in every version that Verily uses.
		let [.., high, low] = app.uuid().into_bytes();
		let queue = usize::from(u16::from_be_bytes([high, low])) % QUEUES;
		let turn = tokio::time::timeout_at(end.into(), self.0[queue].lock());
		turn.await.ok().filter(|_| Instant::now() < end)
	}
}

#[cfg(test)]
mod tests {
	use std::time::Duration;

	use super::*;

	#[tokio::test]
	async fn no_turn_comes_after_its_end() {
		let turns = Turns::new();
		let app = Id::from_uuid(uuid::Uuid::from_u128(7));
		let end = |millis| Instant::now() + Duration::from_millis(millis);
		assert!(turns.next(app, end(0)).await.is_none());
		let turn = turns.next(app, end(60_000)).await;
		assert!(turn.is_some());
		assert!(turns.next(app, end(20)).await.is_none());
		drop(turn);
		assert!(turns.next(app, end(60_000)).await.is_some());
	}
}
