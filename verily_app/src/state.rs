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
use std::hash::Hash;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::PoisonError;
use std::time::Duration;

use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationHandle;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryData;
use leptoskit::query::QueryError;
use leptoskit::query::QueryHandle;
use leptoskit::query::QueryObserverOptions;
use leptoskit::query::QueryOptions;
use leptoskit::query::QueryScope;
use leptoskit::query::RefetchOn;
use leptoskit::query::ScopeLike;
use leptoskit::query::use_mutation_in;
use leptoskit::query::use_query;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_with;
use leptoskit::reactive::Owner;
use leptoskit::reactive::use_context;
use leptoskit::rpc::FnError;
use leptoskit::rpc::Operation;
use leptoskit::rpc::client::Args;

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

	/// What the signal under `key` holds, if there is one.
	pub(crate) fn held<T>(&self, key: &str) -> Option<T>
	where
		T: Clone + Send + Sync + 'static,
	{
		let values = self.0.values.lock().unwrap_or_else(PoisonError::into_inner);
		values
			.get(key)?
			.downcast_ref::<RwSignal<T>>()?
			.try_get_untracked()
	}

	/// The keys of the forms whose signal under `name` holds what's `wanted` right
	/// now.
	fn forms_where<T>(&self, name: &str, wanted: impl Fn(T) -> bool) -> Vec<String>
	where
		T: Clone + Send + Sync + 'static,
	{
		let values = self.0.values.lock().unwrap_or_else(PoisonError::into_inner);
		values
			.iter()
			.filter_map(|(key, value)| {
				let form = key.strip_suffix(name)?.strip_suffix('.')?;
				let held = value.downcast_ref::<RwSignal<T>>()?.try_get_untracked()?;
				(form.starts_with("editor.") && wanted(held)).then(|| form.to_owned())
			})
			.collect()
	}

	/// The keys of the forms that hold the draft `action_id`.
	///
	/// Each form keeps the id of its draft under `editor.….saved`. A form that
	/// began as a new action has one too, once it was saved.
	fn forms_holding(&self, action_id: &str) -> Vec<String> {
		self.forms_where("saved", |id: Option<String>| {
			id.as_deref() == Some(action_id)
		})
	}

	/// The key of the new form that chose the id `action_id` for its draft.
	pub(crate) fn form_making(&self, action_id: &str) -> Option<String> {
		self.forms_where("new_id", |id: RwSignal<Option<String>>| {
			id.try_get_untracked().flatten().as_deref() == Some(action_id)
		})
		.pop()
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
		let mut forms = self.forms_holding(action_id);
		// The one it was made in may not know yet that it's saved.
		forms.extend(self.form_making(action_id));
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
///
/// A `FocusRequest` has to be made in a closure. LeptosKit goes by the line
/// that asks for one, and `FocusRequest::new` on its own is the same line
/// everywhere, so two parts of a page could end up with one request. The page
/// itself has to make it, too: one made in a `Show` or a `For` is gone as soon
/// as that builds again.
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

/// Whether asking again can't change what the server says. A question that isn't
/// built with [`query_scope`] takes this as its `with_final_errors`.
pub(crate) fn is_final(error: &FnError) -> bool {
	match error {
		FnError::Server(said) => !verily_api::can_pass(said),
		FnError::Refused { .. } | FnError::Invalid(_) => true,
		FnError::Network(_) | FnError::Decode(_) | FnError::Other(_) => false,
	}
}

/// How the app asks the server for `Q`. Use this one and not LeptosKit's, which
/// takes every error the server names for its last word. Nobody should have to
/// press "Try again" because the database was away for a second, so this asks
/// three more times about a failure that can pass. "Not found" still shows at
/// once.
///
/// That is only safe for reading. A change may have been saved before the server
/// failed, so a change is never sent again by itself.
pub(crate) fn query_scope<Q>() -> QueryScope<Args<Q>, Q::Output, FnError>
where
	Q: Operation,
	Q::Output: Clone,
{
	leptoskit::rpc::client::query_scope::<Q>().with_final_errors(is_final)
}

/// Reads what `args` asks for, as [`query_scope`] does.
#[track_caller]
pub(crate) fn use_rpc_query<Q>(
	args: impl Fn() -> Q + Send + Sync + 'static,
) -> QueryHandle<Q::Output, FnError>
where
	Q: Operation,
	Q::Output: Clone,
{
	use_query(query_scope::<Q>(), move || Args::new(args()))
}

/// How a page reads `key` from the server.
///
/// Every answer draws the page again, and a page that is drawn asks for what is
/// out of date. A failure doesn't change that, so the page would ask without
/// end. It keeps the failure it got on this visit instead, and asks again when
/// something changes. The next visit always asks after a failure, also when what
/// is known is still fresh.
///
/// The screen has to remember what it knew on arrival. A row of a list can't, so
/// that one uses [`row_options`].
#[track_caller]
pub(crate) fn visit_options<S>(scope: &S, key: &S::Key) -> QueryObserverOptions<S::Data, S::Error>
where
	S: ScopeLike,
	S::Key: Hash,
{
	let known = use_query_client().get_query_state(scope, key);
	// Counted, because someone can set their clock back during a visit.
	let failures = known
		.as_ref()
		.map_or(0, |known| known.meta.error_update_count);
	let before = remember_keyed(key, || failures).get_untracked();
	asking(if known.is_none_or(|known| known.error.is_none()) {
		RefetchOn::Stale
	} else if failures == before {
		RefetchOn::Always
	} else {
		RefetchOn::Never
	})
}

/// Reads `request` from the server for a page, with [`visit_options`].
#[track_caller]
pub(crate) fn use_visit_query<Q>(request: Q) -> QueryHandle<Q::Output, FnError>
where
	Q: Operation,
	Q::Output: Clone,
{
	let scope = query_scope::<Q>();
	let args = Args::new(request);
	let options = visit_options(&scope, &args);
	use_query_with(scope, move || args.clone(), options)
}

/// Reads `request` for a page that somebody comes back to, to see what became of
/// something they did elsewhere. So each visit asks, and so does coming back to the
/// window, however fresh the last answer is.
///
/// A page that is only drawn again asks for nothing, for the reason in
/// [`visit_options`].
#[track_caller]
pub(crate) fn use_fresh_query<Q>(request: Q) -> QueryHandle<Q::Output, FnError>
where
	Q: Operation,
	Q::Output: Clone,
{
	let scope = query_scope::<Q>();
	let args = Args::new(request);
	let known = use_query_client().get_query_state(&scope, &args);
	let answers = known.map_or(0, |known| {
		known.meta.data_update_count + known.meta.error_update_count
	});
	let before = remember_keyed(&args, || answers).get_untracked();
	let options = asking(if answers == before {
		RefetchOn::Always
	} else {
		RefetchOn::Never
	});
	use_query_with(
		scope,
		move || args.clone(),
		options.with_stale_time(Duration::ZERO),
	)
}

/// How a row of a list reads `key`, when it offers to try again after a failure.
/// It leaves that to the person, for the reason in [`visit_options`].
pub(crate) fn row_options<S>(scope: &S, key: &S::Key) -> QueryObserverOptions<S::Data, S::Error>
where
	S: ScopeLike,
{
	let known = use_query_client().get_query_state(scope, key);
	asking(if known.is_none_or(|known| known.error.is_none()) {
		RefetchOn::Stale
	} else {
		RefetchOn::Never
	})
}

/// When to ask as the page or row is drawn.
fn asking<T: QueryData, E: QueryError>(when: RefetchOn) -> QueryObserverOptions<T, E> {
	// Each covers one case: nothing was ever read, and something was.
	QueryObserverOptions::new()
		.with_options(QueryOptions::new().with_retry_on_mount(when != RefetchOn::Never))
		.with_refetch_on_mount(when)
}

#[cfg(test)]
mod tests {
	use leptoskit::prelude::Get;
	use leptoskit::prelude::Set;
	use leptoskit::query::QueryClient;
	use leptoskit::reactive::Owner;
	use leptoskit::reactive::provide_context;

	use super::*;
	use crate::handoff;
	use crate::handoff::Device;
	use crate::model::AppProofPhase;
	use crate::model::AttemptStatus;
	use crate::model::EmailSetting;
	use crate::ops::AppProofStatus;
	use crate::ops::CountWaitingAppeals;
	use crate::ops::GetResultEmails;
	use crate::ops::ListMyActions;
	use crate::ops::ListMyApps;
	use crate::ops::ListMyAttempts;
	use crate::ops::ListMyModerationCases;
	use crate::partner_test::assert_asks_once;
	use crate::routes::AppDetail;
	use crate::routes::Capture;
	use crate::routes::Route;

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
			("editor.lost", None),
		];
		for (form, saved) in forms {
			store.signal(&format!("{form}.saved"), || saved.map(str::to_owned));
			store.signal(&format!("{form}.title"), || "typed".to_owned());
			store.signal(&format!("{form}.hydrated"), || true);
		}
		// The answer to its first save got lost, so it only has the id it chose.
		store.signal("editor.lost.new_id", || {
			RwSignal::new(Some("act".to_owned()))
		});
		// The same id elsewhere is not a form.
		store.signal("do.saved", || Some("act".to_owned()));
		store.forget_draft("act");
		for (form, kept) in [
			("editor.act", false),
			("editor.new", false),
			("editor.act2", true),
			("editor.lost", false),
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
		let client = QueryClient::new();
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

	/// A refusal calls these out of date, and then the connection is gone.
	#[test]
	fn a_page_asks_once_for_a_list_that_it_cannot_read() {
		let app = AppDetail {
			app: "first".into(),
		};
		assert_asks_once(Route::Create, |_| {}, ListMyActions {}, Vec::new());
		assert_asks_once(Route::Me, |_| {}, ListMyAttempts {}, Vec::new());
		assert_asks_once(Route::Create, |_| {}, CountWaitingAppeals {}, 1);
		assert_asks_once(Route::Me, |_| {}, CountWaitingAppeals {}, 1);
		assert_asks_once(Route::Apps, |_| {}, ListMyApps {}, Vec::new());
		assert_asks_once(app.into(), |_| {}, ListMyApps {}, Vec::new());
		let decisions = ListMyModerationCases { about: None };
		assert_asks_once(Route::Appeals, |_| {}, decisions, Vec::new());

		// A browser can't capture, and says how the attempt goes on instead.
		let _browser = handoff::on(Device::Browser);
		let no_app = |client: &QueryClient| {
			let proof = AppProofStatus {
				attempt_id: "attempt".into(),
				requirement_id: "photo".into(),
			};
			client.set_query_data(&query_scope::<AppProofStatus>(), proof.into(), None);
		};
		let capture = Route::from(Capture {
			attempt: "attempt".into(),
			requirement: "photo".into(),
		});
		assert_asks_once(capture.clone(), no_app, ListMyAttempts {}, Vec::new());

		// Whoever waits for a reviewer is told whether an email comes.
		let held = |client: &QueryClient| {
			let proof = AppProofStatus {
				attempt_id: "attempt".into(),
				requirement_id: "photo".into(),
			};
			let phase = AppProofPhase::Outcome(AttemptStatus::PendingReview);
			let scope = query_scope::<AppProofStatus>();
			client.set_query_data(&scope, proof.into(), Some(("Hiker".into(), phase)));
		};
		assert_asks_once(capture, held, GetResultEmails {}, EmailSetting::On);
	}

	#[test]
	fn only_a_failure_that_can_pass_is_asked_about_again() {
		use std::sync::atomic::{AtomicUsize, Ordering};
		use std::time::Duration;

		let said = |words: &str| FnError::Server(words.into());
		for (error, asks) in [
			(said("backendUnavailable"), 4),
			(said("something went wrong; try again"), 4),
			(said("the server was too busy to finish this; try again"), 4),
			(FnError::Network("offline".into()), 4),
			(said("notFound"), 1),
			(said("actionUnavailable"), 1),
			(FnError::Invalid("invalidRequest".into()), 1),
		] {
			crate::test_runtime::set_clock(5_000_000);
			let asked = Arc::new(AtomicUsize::new(0));
			let (count, answer) = (asked.clone(), error.clone());
			let server = QueryScope::new(move |_: Args<ListMyAttempts>| {
				count.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<<ListMyAttempts as Operation>::Output, _>(
					answer.clone(),
				))
			})
			.with_name("failing")
			.with_options(query_scope::<ListMyAttempts>().options().clone());
			let page = Owner::new();
			let list = page.with(|| {
				QueryClient::new().provide();
				use_query(server, || Args::new(ListMyAttempts {}))
			});
			crate::test_runtime::advance(Duration::from_secs(60));
			assert_eq!(asked.load(Ordering::SeqCst), asks, "{error}");
			assert_eq!(list.error(), Some(error));
		}
	}

	#[test]
	fn a_failure_is_kept_for_the_visit_that_got_it() {
		use leptoskit::query::QueryScope;
		use leptoskit::remember::ScreenState;
		use std::sync::atomic::{AtomicUsize, Ordering};

		for loaded in [true, false] {
			crate::test_runtime::set_clock(5_000_000);
			let asked = Arc::new(AtomicUsize::new(0));
			let count = asked.clone();
			let scope = QueryScope::new(move |_: u8| {
				count.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<u8, _>("offline".to_owned()))
			})
			.with_name("failing")
			.with_retry(false);
			let client = QueryClient::new();
			if loaded {
				client.set_query_data(&scope, 1, 1);
			}
			// Draws the page once what it knows is out of date, and counts what it
			// asks. A visit remembers what it knew on arrival.
			let draw = |visit: &ScreenState| {
				drop(client.invalidate_query(&scope, &1));
				let page = Owner::new();
				page.with(|| {
					client.provide();
					visit.provide();
					visit.build(|| {
						let options = visit_options(&scope, &1);
						use_query_with(scope.clone(), || 1, options);
					});
				});
				crate::test_runtime::settle();
				page.cleanup();
				asked.swap(0, Ordering::SeqCst)
			};
			let visit = ScreenState::new();
			assert_eq!(draw(&visit), 1, "loaded: {loaded}");
			assert_eq!(draw(&visit), 0, "loaded: {loaded}");
			crate::test_runtime::set_clock(1_000_000);
			assert_eq!(draw(&visit), 0, "loaded: {loaded}");
			assert_eq!(draw(&ScreenState::new()), 1, "loaded: {loaded}");
		}
	}

	/// Someone asked again, that failed, and they left. What was known before is
	/// new enough to show, but the page would say that it couldn't be read.
	#[test]
	fn a_failure_is_not_kept_for_the_next_visit_because_older_data_is_fresh() {
		use leptoskit::query::{QueryDefaults, QueryScope};
		use leptoskit::remember::ScreenState;
		use std::sync::atomic::{AtomicUsize, Ordering};
		use std::time::Duration;

		crate::test_runtime::set_clock(5_000_000);
		let asked = Arc::new(AtomicUsize::new(0));
		let count = asked.clone();
		// Only the first question fails.
		let scope = QueryScope::new(move |_: u8| {
			let failed = count.fetch_add(1, Ordering::SeqCst) == 0;
			std::future::ready(if failed {
				Err("offline".to_owned())
			} else {
				Ok(2)
			})
		})
		.with_name("failing")
		.with_retry(false);
		let client = QueryClient::new()
			.with_defaults(QueryDefaults::new().with_stale_time(Duration::from_secs(30)));
		client.set_query_data(&scope, 1, 1);
		let draw = |visit: &ScreenState, again: bool| {
			let page = Owner::new();
			page.with(|| {
				client.provide();
				visit.provide();
				visit.build(|| {
					let options = visit_options(&scope, &1);
					let known = use_query_with(scope.clone(), || 1, options);
					if again {
						known.refetch();
					}
				});
			});
			crate::test_runtime::settle();
			page.cleanup();
			asked.load(Ordering::SeqCst)
		};
		let visit = ScreenState::new();
		assert_eq!(draw(&visit, false), 0);
		assert_eq!(draw(&visit, true), 1);
		// LeptosKit asks nothing twice within two seconds.
		crate::test_runtime::advance(Duration::from_secs(3));
		assert_eq!(draw(&visit, false), 1);
		let next = ScreenState::new();
		assert_eq!(draw(&next, false), 2);
		crate::test_runtime::advance(Duration::from_secs(3));
		assert_eq!(draw(&next, false), 2, "it was answered");
	}
}
