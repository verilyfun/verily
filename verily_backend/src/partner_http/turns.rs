//! The order in which one App's requests are answered.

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

	/// Waits until every request of this App that came before has had its turn.
	/// The turn lasts until the guard is dropped.
	pub(super) async fn next(&self, app: Id<VerilyAppRow>) -> MutexGuard<'_, ()> {
		// The last bytes of an id are random in every version that Verily uses.
		let [.., high, low] = app.uuid().into_bytes();
		let queue = usize::from(u16::from_be_bytes([high, low])) % QUEUES;
		self.0[queue].lock().await
	}
}
