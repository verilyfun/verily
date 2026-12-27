//! Screen state that outlives a rebuild.
//!
//! leptoskit rebuilds a screen whenever a signal it read changes: the
//! browser re-renders it from one closure, and the native runtime calls the
//! screen function again. A signal created with `RwSignal::new` inside a
//! screen is created again on every rebuild, so typing into a field or
//! choosing a filter would be forgotten the moment the screen redraws.
//! [`remember`] hands back the same value each time instead, keyed by the
//! screen and what it is about.

use std::any::Any;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;

use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::query::MutationHandle;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryData;
use leptoskit::query::QueryError;
use leptoskit::query::RefetchOn;
use leptoskit::query::ScopeLike;
use leptoskit::query::use_mutation_in;
use leptoskit::query::use_query_client;
use leptoskit::reactive::Owner;
use leptoskit::reactive::use_context;

/// Values that live as long as the app, by key.
#[derive(Clone, Default)]
pub struct Store(Arc<SessionState>);

struct SessionState {
	values: Mutex<HashMap<String, Box<dyn Any + Send + Sync>>>,
	owner: Owner,
}

impl Default for SessionState {
	fn default() -> Self {
		// A session can start inside a render. Its handles must outlive that render.
		Self {
			values: Mutex::default(),
			owner: Owner::new_root(None),
		}
	}
}

impl Drop for SessionState {
	fn drop(&mut self) {
		self.owner.cleanup();
	}
}

impl Store {
	/// The signal stored under `key`, created from `init` the first time.
	///
	/// # Panics
	///
	/// When `key` already holds a value of another type: two screens chose
	/// the same key.
	pub fn signal<T>(&self, key: &str, init: impl FnOnce() -> T) -> RwSignal<T>
	where
		T: Send + Sync + 'static,
	{
		let mut values = self.0.values.lock().unwrap_or_else(PoisonError::into_inner);
		let value = values
			.entry(key.to_owned())
			.or_insert_with(|| Box::new(self.0.owner.with(|| RwSignal::new(init()))))
			.downcast_ref::<RwSignal<T>>()
			.unwrap_or_else(|| panic!("`{key}` holds a different type: keys must be unique"));
		*value
	}

	/// The keys of every signal that holds exactly `wanted` right now.
	fn keys_holding<T>(&self, wanted: &T) -> Vec<String>
	where
		T: Clone + PartialEq + Send + Sync + 'static,
	{
		let values = self.0.values.lock().unwrap_or_else(PoisonError::into_inner);
		values
			.iter()
			.filter(|(_, value)| {
				value
					.downcast_ref::<RwSignal<T>>()
					.and_then(GetUntracked::try_get_untracked)
					.is_some_and(|held| held == *wanted)
			})
			.map(|(key, _)| key.clone())
			.collect()
	}

	/// The keys of the forms that hold the draft `action_id`.
	///
	/// Each form keeps the id of its draft under `editor.….saved`. A form that
	/// began as a new action has one too, once it was saved.
	fn forms_holding(&self, action_id: &str) -> Vec<String> {
		self.keys_holding(&Some(action_id.to_owned()))
			.into_iter()
			.filter(|key| key.starts_with("editor."))
			.filter_map(|key| key.strip_suffix(".saved").map(str::to_owned))
			.collect()
	}

	/// The key of the form that holds the draft `action_id`, if there is one.
	///
	/// There can be two: the draft was opened from the list before the form it
	/// was made in heard that it's saved. Then `editor.<id>` stays the one, so
	/// an open page never changes forms.
	pub(crate) fn form_holding(&self, action_id: &str) -> Option<String> {
		let own = format!("editor.{action_id}");
		self.forms_holding(action_id)
			.into_iter()
			.max_by_key(|form| *form == own)
	}

	/// Forgets the forms that hold the draft `action_id`, so the next editor
	/// starts from the server's copy instead of saving old text over it.
	pub(crate) fn forget_draft(&self, action_id: &str) {
		let forms = self.forms_holding(action_id);
		self.0
			.values
			.lock()
			.unwrap_or_else(PoisonError::into_inner)
			.retain(|key, _| {
				!forms
					.iter()
					.any(|form| key.starts_with(&format!("{form}.")))
			});
	}
}

/// The whole session's store, for a screen that keeps its own values in one
/// that ends with the visit.
#[derive(Clone)]
pub(crate) struct Session(pub(crate) Store);

/// The signal stored under `key` in the provided [`Store`], created from
/// `init` the first time. Without a store, as in a one-off render, it is a
/// fresh signal.
pub fn remember<T>(key: &str, init: impl FnOnce() -> T) -> RwSignal<T>
where
	T: Send + Sync + 'static,
{
	match use_context::<Store>() {
		Some(store) => store.signal(key, init),
		None => RwSignal::new(init()),
	}
}

/// A mutation observer that survives screen rebuilds, including its pending
/// state. The explicit client comes from the screen, before entering the
/// store's independent owner.
pub fn mutation<V, T, E, C>(
	key: &str,
	scope: MutationScope<V, T, E, C>,
) -> MutationHandle<V, T, E, C>
where
	V: QueryData,
	T: QueryData,
	E: QueryError,
	C: QueryData,
{
	let client = use_query_client();
	remember(key, || use_mutation_in(client, scope)).get()
}

/// Whether a page asks the server about `key` when it's drawn, for someone who
/// `arrived` then.
///
/// An answer that was called out of date stays so when asking again is refused,
/// and every answer draws the page again. So a page that shows a refusal would
/// ask without end. It keeps the refusal it got on this visit instead.
pub(crate) fn ask_when_drawn<S: ScopeLike>(
	scope: &S,
	key: &S::Key,
	arrived: u64,
	refused: impl Fn(&S::Error) -> bool,
) -> RefetchOn {
	let known = use_query_client().get_query_state(scope, key);
	let kept = known.is_some_and(|known| {
		known.error.is_some_and(|error| refused(&error))
			&& known.meta.error_updated_at.is_some_and(|at| at >= arrived)
	});
	if kept {
		RefetchOn::Never
	} else {
		RefetchOn::Stale
	}
}

#[cfg(test)]
mod tests {
	use leptoskit::prelude::Get;
	use leptoskit::prelude::Set;
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::provide_context;

	use super::*;

	#[test]
	fn a_session_started_during_render_owns_its_signals_until_the_last_store_drops() {
		let render = Owner::new();
		let store = render.with(Store::default);
		let draft = store.signal("draft", || 7);
		let session = store.clone();
		drop(store);
		render.cleanup();
		assert_eq!(draft.try_get(), Some(7));
		drop(session);
		assert_eq!(draft.try_get(), None);
	}

	#[test]
	fn forgetting_a_draft_empties_only_the_forms_that_hold_it() {
		let store = Store::default();
		let forms = [
			("editor.act", Some("act")),
			("editor.new", Some("act")),
			("editor.act2", Some("act2")),
		];
		for (form, saved) in forms {
			store.signal(&format!("{form}.saved"), || saved.map(str::to_owned));
			store.signal(&format!("{form}.title"), || "typed".to_owned());
			store.signal(&format!("{form}.hydrated"), || true);
		}
		// The same id elsewhere is not a form.
		store.signal("do.saved", || Some("act".to_owned()));
		store.forget_draft("act");
		for (form, kept) in [
			("editor.act", false),
			("editor.new", false),
			("editor.act2", true),
		] {
			let title = store.signal(&format!("{form}.title"), String::new);
			assert_eq!(title.get() == "typed", kept, "{form}");
			let hydrated = store.signal(&format!("{form}.hydrated"), || false);
			assert_eq!(hydrated.get(), kept, "{form}");
		}
		let other = store.signal("do.saved", || None::<String>);
		assert_eq!(other.get().as_deref(), Some("act"));
	}

	#[test]
	fn a_draft_stays_in_the_form_it_was_made_in_unless_it_has_one_of_its_own() {
		let store = Store::default();
		let hold = |form: &str, id: &str| {
			store.signal(&format!("{form}.saved"), || Some(id.to_owned()));
		};
		hold("editor.new.0", "lake");
		hold("editor.copy.river.1", "pond");
		// The same id elsewhere is not a form.
		hold("do", "oak");
		let form = |id| store.form_holding(id);
		assert_eq!(form("lake").as_deref(), Some("editor.new.0"));
		assert_eq!(form("pond").as_deref(), Some("editor.copy.river.1"));
		assert_eq!(form("oak"), None);

		hold("editor.lake", "lake");
		assert_eq!(form("lake").as_deref(), Some("editor.lake"));
		store.forget_draft("lake");
		assert_eq!(form("lake"), None);
	}

	#[test]
	fn a_remembered_signal_survives_a_rebuild() {
		let store = Store::default();
		let first = Owner::new();
		let chosen = first.with(|| {
			provide_context(store.clone());
			let filter = remember("do.filter", || 0);
			filter.set(3);
			filter.get()
		});
		drop(first);
		let second = Owner::new();
		let again = second.with(|| {
			provide_context(store.clone());
			remember("do.filter", || 0).get()
		});
		assert_eq!((chosen, again), (3, 3));
	}

	#[test]
	fn a_callback_can_write_through_its_original_handle_after_render_cleanup() {
		let store = Store::default();
		let render = Owner::new();
		let original = render.with(|| {
			provide_context(store.clone());
			remember("sign_in.notice", String::new)
		});
		render.cleanup();
		original.set("Please check your code".to_owned());
		render.with(|| {
			provide_context(store);
			assert_eq!(
				remember("sign_in.notice", String::new).get(),
				"Please check your code"
			);
		});
	}

	#[test]
	fn a_pending_mutation_stays_pending_after_render_cleanup() {
		crate::test_runtime::install();
		let store = Store::default();
		let client = leptoskit::query::QueryClient::new();
		let scope = MutationScope::new(|()| std::future::pending::<Result<(), ()>>());
		let render = Owner::new();
		let start = render.with(|| {
			provide_context(store.clone());
			client.provide();
			mutation("sign_in.send", scope.clone())
		});
		start.mutate(());
		render.cleanup();
		render.with(|| {
			provide_context(store);
			client.provide();
			assert!(mutation("sign_in.send", scope).is_pending());
		});
	}

	#[test]
	fn without_a_store_each_call_is_fresh() {
		Owner::new().with(|| {
			remember("do.filter", || 0).set(5);
			assert_eq!(remember("do.filter", || 0).get(), 0);
		});
	}

	#[test]
	#[should_panic(expected = "keys must be unique")]
	fn one_key_holds_one_type() {
		let store = Store::default();
		Owner::new().with(|| {
			let _ = store.signal("shared", || 0_u8);
			let _ = store.signal("shared", String::new);
		});
	}

	#[test]
	fn a_refusal_is_kept_for_the_visit_that_got_it() {
		use leptoskit::query::{QueryClient, QueryScope};

		crate::test_runtime::set_clock(5_000);
		let client = QueryClient::new();
		let scope = QueryScope::new(|_: u8| std::future::ready(Err::<u8, _>("gone".to_owned())))
			.with_name("refused")
			.with_retry(false);
		client.set_query_data(&scope, 1, 1);
		Owner::new().with(|| {
			client.provide();
			let _shown = leptoskit::query::use_query(scope.clone(), || 1);
			let ask = |arrived| ask_when_drawn(&scope, &1, arrived, |error| error == "gone");
			assert_eq!(ask(4_000), RefetchOn::Stale);
			drop(client.invalidate_query(&scope, &1));
			crate::test_runtime::settle();
			assert_eq!(ask(4_000), RefetchOn::Never);
			// They left and came back later.
			assert_eq!(ask(6_000), RefetchOn::Stale);
			let other = ask_when_drawn(&scope, &1, 4_000, |error| error == "busy");
			assert_eq!(other, RefetchOn::Stale);
		});
	}
}
