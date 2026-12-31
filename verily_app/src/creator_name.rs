//! The name that other people see on what someone posts, and where they choose
//! it: their account, in Settings.

use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryClient;
use leptoskit::query::QueryFilter;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;

use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::CreatorName;
use crate::ops::GetAction;
use crate::ops::GetCreatorName;
use crate::ops::ListAvailableActions;
use crate::ops::SetCreatorName;
use crate::state::is_final;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_visit_query;
use crate::theme;

/// The longest name the server takes.
const LENGTH: usize = 80;

/// What the button says came of the last press on Save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
	Saved,
	/// It isn't about the name.
	Failed(&'static str),
}

/// What to change about a name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wrong {
	/// As it stands in the field. Until they type, that shows the name they have,
	/// and another device can change it.
	name: String,
	why: &'static str,
	/// Whether a screen reader says it at once, because nothing takes the focus to
	/// the field.
	alert: bool,
}

impl Wrong {
	fn at_field(self) -> chrome::FieldError {
		chrome::FieldError {
			id: "public-name-problem".into(),
			text: self.why.into(),
			alert: self.alert,
		}
	}
}

/// The name as it is now, and the way to change it.
pub(crate) fn settings() -> Element {
	form(mutation_scope::<SetCreatorName>())
}

fn form(scope: MutationScope<SetCreatorName, CreatorName, FnError>) -> Element {
	let l10n = use_l10n();
	let query = use_visit_query(GetCreatorName {});
	// What they typed since the last save, also after they looked elsewhere.
	let typed = remember("settings.name", || None::<String>);
	let answer = remember("settings.name_answer", || None::<Answer>);
	// It stays until the name changes or is saved, whatever else fails.
	let wrong = remember("settings.name_wrong", || None::<Wrong>);
	// An answer belongs to the visit that got it.
	remember_keyed("settings.name", || {
		answer.set(None);
		wrong.set(None);
	});
	let scope = saving(scope, typed, answer, wrong, l10n);
	let save = mutation("settings.save_name", scope);
	let Some(current) = query.data() else {
		return if query.is_error() {
			View()
				.class(theme::STACK)
				.child(chrome::Body(l10n.settings_name_unavailable()))
				.child(chrome::Quiet(
					l10n.dialog_retry(),
					move || {
						query.refetch();
					},
					false,
					631,
				))
		} else {
			chrome::Loading(l10n.settings_name_loading())
		};
	};
	let known = if current.placeholder {
		String::new()
	} else {
		current.name.clone()
	};
	let field = FocusRequest::new();
	let written = move || typed.get().unwrap_or_else(|| known.clone());
	let shown = written();
	let button = if save.is_pending() {
		chrome::Waiting(l10n.settings_name_save(), true)
	} else {
		chrome::Primary(
			l10n.settings_name_save(),
			move || {
				if save.is_pending() {
					return;
				}
				answer.set(None);
				let name = written();
				if let Some(why) = problem(&name, l10n) {
					let alert = false;
					wrong.set(Some(Wrong { name, why, alert }));
					field.request();
					return;
				}
				save.mutate(SetCreatorName { name });
			},
			false,
			633,
		)
	};
	let said = answer.get().map(|answer| match answer {
		Answer::Failed(why) => chrome::Body(why).role(Role::Alert),
		Answer::Saved => chrome::Body(l10n.settings_name_saved()).role(Role::Status),
	});
	// While it's sent again, nobody knows. If it's still wrong, a screen reader says
	// so again once it's back.
	let shown_wrong = wrong
		.get()
		.filter(|wrong| wrong.name == shown && !save.is_pending())
		.map(Wrong::at_field);
	View()
		.class(theme::STACK)
		// Sets an answer apart from the sentence about signing out.
		.class("pb-3")
		.child(chrome::Body(l10n.settings_name_shown(&current.name)))
		.child(chrome::Field(
			l10n.settings_name_label(),
			shown,
			move |next| {
				typed.set(Some(next.to_owned()));
				answer.set(None);
				wrong.set(None);
			},
			None,
			false,
			635,
			shown_wrong,
			Some(field),
		))
		.child(
			View()
				.class("flex flex-col gap-2")
				.child(button)
				.children(said),
		)
}

/// `scope`, with what its answers change on the screen: the `typed` name, the
/// `answer` about it, and what is `wrong` with it.
fn saving(
	scope: MutationScope<SetCreatorName, CreatorName, FnError>,
	typed: RwSignal<Option<String>>,
	answer: RwSignal<Option<Answer>>,
	wrong: RwSignal<Option<Wrong>>,
	l10n: L10n,
) -> MutationScope<SetCreatorName, CreatorName, FnError> {
	// Someone can type on while it's being saved, and would take an answer about
	// what they sent for one about what they see. Or they've signed out.
	let still_there = move |sent: String| {
		typed
			.try_get_untracked()
			.is_some_and(|typed| typed.is_none_or(|now| now == sent))
	};
	let saved = move |sent: String, client: &QueryClient| {
		if still_there(sent) {
			typed.set(None);
			wrong.set(None);
			answer.set(Some(Answer::Saved));
		}
		drop(client.invalidate_scope(&query_scope::<GetAction>()));
		drop(client.invalidate_scope(&query_scope::<ListAvailableActions>()));
	};
	scope
		.with_on_success(move |args| {
			let client = args.client;
			let (name, own) = (query_scope::<GetCreatorName>(), GetCreatorName {}.into());
			// A read that began before the save can still bring the old name.
			client.cancel_queries(QueryFilter::key(&name, &own));
			client.set_query_data(&name, own, args.data);
			saved(args.variables.name, &client);
		})
		.with_on_error(move |args| {
			let (sent, client) = (args.variables.name, args.client);
			if still_there(sent.clone()) {
				match refusal(&args.error, l10n) {
					// They may be somewhere else by now, so the focus stays there.
					Ok(why) => wrong.set(Some(Wrong {
						name: sent.clone(),
						why,
						alert: true,
					})),
					Err(why) => answer.set(Some(Answer::Failed(why))),
				}
			}
			let signed_out = typed.try_get_untracked().is_none();
			if signed_out || is_final(&args.error) {
				return;
			}
			// The server can have saved it, and only its answer got lost.
			Executor::spawn_local(async move {
				let (name, own) = (query_scope::<GetCreatorName>(), GetCreatorName {}.into());
				// Or this would wait for a read that began before the save.
				client.cancel_queries(QueryFilter::key(&name, &own));
				drop(client.invalidate_query(&name, &own));
				let now = client.fetch_query(&name, own).await;
				if now.is_ok_and(|now| !now.placeholder && now.name == sent.trim()) {
					saved(sent, &client);
				}
			});
		})
}

/// What to change about a name before the server sees it, if anything.
fn problem(name: &str, l10n: L10n) -> Option<&'static str> {
	let name = name.trim();
	if name.is_empty() {
		Some(l10n.settings_name_required())
	} else if name.chars().count() > LENGTH {
		Some(l10n.apps_name_too_long())
	} else {
		None
	}
}

/// What to change about a name that the server didn't take, or else why it
/// wasn't saved.
fn refusal(error: &FnError, l10n: L10n) -> Result<&'static str, &'static str> {
	if error.code() == Some("rate_limited") {
		return Err(l10n.settings_name_too_often());
	}
	match error.message() {
		"nameRequired" => Ok(l10n.settings_name_required()),
		"nameTooLong" => Ok(l10n.apps_name_too_long()),
		"nameUnsafe" => Ok(l10n.settings_name_unsafe()),
		"nameReserved" => Ok(l10n.settings_name_reserved()),
		_ => Err(l10n.settings_name_failed()),
	}
}

#[cfg(test)]
mod tests {
	use std::sync::Arc;
	use std::sync::Mutex;
	use std::time::Duration;

	use leptoskit::native::NativeEvent;
	use leptoskit::query::QueryScope;
	use leptoskit::query::sleep;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit::rpc::client::Args;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;
	use crate::follow::tests::Led;
	use crate::partner_test::ButtonState;
	use crate::partner_test::Visit;
	use crate::partner_test::any_action;
	use crate::partner_test::button;
	use crate::partner_test::tester;
	use crate::partner_test::wrong;
	use crate::session_tests::signed_in;
	use crate::test_runtime::advance;
	use crate::test_runtime::set_clock;
	use crate::test_runtime::settle;

	const NAME: &str = "Your public name";
	const SAVE: &str = "Save name";
	const SAVED: &str = "Saved. Actions you've already posted show it too.";
	const FAILED: &str = "We couldn't save your name. Try again.";
	const RESERVED: &str =
		"People could think that name is Verily's own. Choose one without the word “Verily”.";

	fn field() -> Finder {
		Finder::aria_role(Role::TextBox, NAME)
	}

	fn named(name: &str) -> CreatorName {
		CreatorName {
			name: name.into(),
			placeholder: name == "Verily member",
		}
	}

	/// The form of someone called `name`. The server gives `answers` in turn.
	fn form_of(
		name: &str,
		answers: Vec<Result<CreatorName, FnError>>,
	) -> (WidgetTester, Arc<Mutex<Vec<String>>>) {
		let sent = Arc::new(Mutex::new(Vec::new()));
		let (calls, answers) = (sent.clone(), Mutex::new(answers.into_iter()));
		let scope = MutationScope::new(move |rename: SetCreatorName| {
			calls.lock().unwrap().push(rename.name);
			std::future::ready(answers.lock().unwrap().next().expect("an answer"))
		});
		let mut known = Some(named(name));
		let ui = tester(move || {
			if let Some(known) = known.take() {
				use_query_client().set_query_data(
					&query_scope::<GetCreatorName>(),
					GetCreatorName {}.into(),
					known,
				);
			}
			form(scope.clone())
		});
		(ui, sent)
	}

	fn value(ui: &WidgetTester) -> String {
		let field = ui.find(&field()).unwrap();
		field.props.value.clone().unwrap_or_default()
	}

	fn says(ui: &WidgetTester, role: Role, text: &str) -> bool {
		ui.find(&Finder::aria_role(role, text)).is_ok()
	}

	#[test]
	fn someone_without_a_name_sees_what_people_see_and_chooses_one() {
		let (mut ui, sent) = form_of("Verily member", vec![Ok(named("Ada"))]);
		assert!(
			ui.tree()
				.contains("On actions you post, people see “Verily member”.")
		);
		// Nobody typed that name, so it isn't theirs to edit.
		assert_eq!(value(&ui), "");

		ui.enter_text(&field(), " Ada ").unwrap();
		ui.tap(&button(SAVE)).unwrap();
		let waiting = ui.find(&button(SAVE)).unwrap();
		assert_eq!(ButtonState::of(&waiting), ButtonState::BUSY);
		settle();
		ui.pump();
		assert_eq!(*sent.lock().unwrap(), [" Ada "]);
		assert!(says(&ui, Role::Status, SAVED));
		assert!(ui.tree().contains("people see “Ada”."));
		assert_eq!(value(&ui), "Ada");

		ui.enter_text(&field(), "Ada L").unwrap();
		assert!(!says(&ui, Role::Status, SAVED), "that isn't saved yet");
	}

	/// A server that needs a second to save a name, and then says `answer`.
	fn slow_to_save(
		answer: Result<CreatorName, FnError>,
	) -> MutationScope<SetCreatorName, CreatorName, FnError> {
		MutationScope::new(move |_: SetCreatorName| {
			let answer = answer.clone();
			async move {
				sleep(Duration::from_secs(1)).await;
				answer
			}
		})
	}

	#[test]
	fn a_read_that_began_before_the_save_does_not_bring_the_old_name_back() {
		set_clock(1_800_000_000_000);
		// It read the name before the change, and its answer takes longer.
		let server = QueryScope::new(|_: Args<GetCreatorName>| async {
			sleep(Duration::from_secs(5)).await;
			Ok::<_, FnError>(named("Ada"))
		})
		.with_name(query_scope::<GetCreatorName>().name());
		let queries = Arc::new(Mutex::new(None));
		let (known, scope) = (queries.clone(), slow_to_save(Ok(named("Bea"))));
		let mut ui = tester(move || {
			known.lock().unwrap().get_or_insert_with(|| {
				let client = use_query_client();
				client.set_query_data(&server, GetCreatorName {}.into(), named("Ada"));
				drop(client.invalidate_scope(&server));
				client
			});
			form(scope.clone())
		});
		let client = queries.lock().unwrap().clone().unwrap();
		assert_eq!(
			client.fetching_count(),
			1,
			"Settings reads an old name again"
		);
		ui.enter_text(&field(), "Bea").unwrap();
		ui.tap(&button(SAVE)).unwrap();
		for seconds in [1, 10] {
			advance(Duration::from_secs(seconds));
			ui.pump();
			assert!(says(&ui, Role::Status, SAVED));
			assert!(ui.tree().contains("people see “Bea”."), "{}", ui.tree());
			assert_eq!(value(&ui), "Bea");
		}
	}

	#[test]
	fn an_answer_only_shows_while_the_field_holds_what_was_sent() {
		let refused = || Err(FnError::Invalid("nameReserved".into()));
		for (answer, role, words, shown) in [
			(Ok(named("Bea")), Role::Status, SAVED, "people see “Bea”."),
			(refused(), Role::Alert, RESERVED, "people see “Ada”."),
		] {
			for (typed, said) in [("Beatrice", false), ("Bea", true)] {
				set_clock(1_800_000_000_000);
				let (mut known, scope) = (Some(named("Ada")), slow_to_save(answer.clone()));
				let mut ui = tester(move || {
					if let Some(known) = known.take() {
						let own = query_scope::<GetCreatorName>();
						use_query_client().set_query_data(&own, GetCreatorName {}.into(), known);
					}
					form(scope.clone())
				});
				ui.enter_text(&field(), "Bea").unwrap();
				ui.tap(&button(SAVE)).unwrap();
				ui.enter_text(&field(), "Beatrice").unwrap();
				ui.enter_text(&field(), typed).unwrap();
				advance(Duration::from_secs(1));
				ui.pump();
				assert_eq!(says(&ui, role, words), said, "{typed}: {words}");
				assert_eq!(value(&ui), typed);
				assert!(ui.tree().contains(shown), "{typed}: {}", ui.tree());
			}
		}
	}

	#[test]
	fn a_refused_name_says_why_until_it_changes_or_is_saved() {
		let refused = || Err(FnError::Invalid("nameReserved".into()));
		let limited = FnError::Refused {
			status: 429,
			code: "rate_limited".into(),
			message: "private diagnostic".into(),
			retry_after: None,
		};
		let answers = vec![refused(), Err(limited), refused(), Ok(named("Bea"))];
		let (mut ui, _) = form_of("Ada", answers);
		ui.enter_text(&field(), "Bea").unwrap();
		for failed in [false, true, false] {
			ui.tap(&button(SAVE)).unwrap();
			// A screen reader says it again once it's back.
			assert_eq!(wrong(&ui, NAME), None);
			settle();
			ui.pump();
			assert_eq!(wrong(&ui, NAME).as_deref(), Some(RESERVED));
			assert!(says(&ui, Role::Alert, RESERVED));
			assert_eq!(ui.tree().contains("a lot of changes"), failed);
		}
		ui.tap(&button(SAVE)).unwrap();
		settle();
		ui.pump();
		assert_eq!(wrong(&ui, NAME), None);
		assert!(says(&ui, Role::Status, SAVED));
	}

	/// The field shows the name they have until they type, and they can choose
	/// another one on another device.
	#[test]
	fn a_name_from_another_device_is_not_called_wrong_for_the_one_before() {
		let old = "Verily fan";
		for (before, answers, why) in [
			(
				"Verily member",
				vec![],
				"Type the name you want people to see.",
			),
			(
				old,
				vec![Err(FnError::Invalid("nameReserved".into()))],
				RESERVED,
			),
		] {
			let client = Arc::new(Mutex::new(None));
			let (seen, answers) = (client.clone(), Mutex::new(answers.into_iter()));
			let scope = MutationScope::new(move |_: SetCreatorName| {
				std::future::ready(answers.lock().unwrap().next().expect("an answer"))
			});
			let read = |client: &QueryClient, name| {
				let own = query_scope::<GetCreatorName>();
				client.set_query_data(&own, GetCreatorName {}.into(), named(name));
			};
			let mut ui = tester(move || {
				seen.lock().unwrap().get_or_insert_with(|| {
					let client = use_query_client();
					read(&client, before);
					client
				});
				form(scope.clone())
			});
			ui.tap(&button(SAVE)).unwrap();
			settle();
			ui.pump();
			assert_eq!(wrong(&ui, NAME).as_deref(), Some(why), "{before}");
			read(client.lock().unwrap().as_ref().unwrap(), "Ada");
			ui.pump();
			assert_eq!(value(&ui), "Ada", "{before}");
			assert_eq!(wrong(&ui, NAME), None, "{before}");
			assert!(!ui.tree().contains(why), "{before}");
		}
	}

	#[test]
	fn a_save_whose_answer_got_lost_shows_what_the_server_has() {
		let lost = || FnError::Network("private diagnostic".into());
		let broke = FnError::Server("backendUnavailable".into());
		let refused = FnError::Invalid("nameReserved".into());
		let page = || GetAction {
			action_id: "river".into(),
		};
		for (error, before, sent, now, typed, reads, answer) in [
			(lost(), "Ada", " Bea ", "Bea", None, 1, Some(SAVED)),
			(broke, "Ada", "Bea", "Bea", None, 1, Some(SAVED)),
			(lost(), "Ada", "Bea", "Ada", None, 1, Some(FAILED)),
			(lost(), "Ada", "Bea", "Bea", Some("Beatrice"), 1, None),
			// Only an account without a name of its own has this one.
			(
				lost(),
				"Verily member",
				"Verily member",
				"Verily member",
				None,
				1,
				Some(FAILED),
			),
			(refused, "Ada", "Bea", "Ada", None, 0, Some(RESERVED)),
		] {
			set_clock(1_800_000_000_000);
			let asked = Arc::new(Mutex::new(0));
			let count = asked.clone();
			let server = QueryScope::new(move |_: Args<GetCreatorName>| {
				*count.lock().unwrap() += 1;
				async move {
					sleep(Duration::from_secs(1)).await;
					Ok::<_, FnError>(named(now))
				}
			})
			.with_name(query_scope::<GetCreatorName>().name());
			let queries = Arc::new(Mutex::new(None));
			let (known, scope) = (queries.clone(), slow_to_save(Err(error)));
			let mut ui = tester(move || {
				known.lock().unwrap().get_or_insert_with(|| {
					let client = use_query_client();
					client.set_query_data(&server, GetCreatorName {}.into(), named(before));
					let action = query_scope::<GetAction>();
					client.set_query_data(&action, page().into(), any_action());
					client
				});
				form(scope.clone())
			});
			ui.enter_text(&field(), sent).unwrap();
			ui.tap(&button(SAVE)).unwrap();
			advance(Duration::from_secs(1));
			ui.pump();
			let first = if reads == 0 { RESERVED } else { FAILED };
			assert!(says(&ui, Role::Alert, first), "{}", ui.tree());
			if let Some(typed) = typed {
				ui.enter_text(&field(), typed).unwrap();
			}
			advance(Duration::from_secs(1));
			ui.pump();
			assert_eq!(*asked.lock().unwrap(), reads, "{sent}, now {now}");
			assert!(ui.tree().contains(&format!("people see “{now}”.")));
			for (role, words) in [
				(Role::Status, SAVED),
				(Role::Alert, FAILED),
				(Role::Alert, RESERVED),
			] {
				let said = says(&ui, role, words);
				assert_eq!(said, answer == Some(words), "{sent}, now {now}: {words}");
			}
			let saved = now == "Bea";
			let kept = if saved { now } else { sent };
			assert_eq!(value(&ui), typed.unwrap_or(kept));
			let client = queries.lock().unwrap().clone().unwrap();
			let action = client.get_query_state(&query_scope::<GetAction>(), &page().into());
			assert_eq!(action.unwrap().meta.is_invalidated, saved);
		}
	}

	#[test]
	fn an_older_read_does_not_bring_the_old_name_back_after_a_lost_answer() {
		set_clock(1_800_000_000_000);
		let asked = Arc::new(Mutex::new(0));
		let count = asked.clone();
		// The first read began before the save, and takes longer than the next.
		let server = QueryScope::new(move |_: Args<GetCreatorName>| {
			let mut asked = count.lock().unwrap();
			*asked += 1;
			let (seconds, name) = if *asked == 1 { (5, "Ada") } else { (1, "Bea") };
			async move {
				sleep(Duration::from_secs(seconds)).await;
				Ok::<_, FnError>(named(name))
			}
		})
		.with_name(query_scope::<GetCreatorName>().name());
		let owner = Owner::new();
		let here = owner.with(|| RwSignal::new(true));
		let lost = Err(FnError::Network("private diagnostic".into()));
		let (mut server, scope) = (Some(server), slow_to_save(lost));
		let mut ui = tester(move || {
			if let Some(server) = server.take() {
				let client = use_query_client();
				client.set_query_data(&server, GetCreatorName {}.into(), named("Ada"));
				drop(client.invalidate_scope(&server));
			}
			if here.get() {
				form(scope.clone())
			} else {
				chrome::Body("Create")
			}
		});
		settle();
		assert_eq!(*asked.lock().unwrap(), 1);
		ui.enter_text(&field(), "Bea").unwrap();
		ui.tap(&button(SAVE)).unwrap();
		here.set(false);
		ui.pump();
		for seconds in [1, 1, 10] {
			advance(Duration::from_secs(seconds));
			ui.pump();
		}
		assert_eq!(*asked.lock().unwrap(), 2);
		here.set(true);
		ui.pump();
		assert!(ui.tree().contains("people see “Bea”."), "{}", ui.tree());
		assert_eq!(value(&ui), "Bea");
	}

	#[test]
	fn an_answer_shows_to_someone_who_left_settings_and_came_back() {
		let refused = Err(FnError::Invalid("nameReserved".into()));
		for (answer, role, words, shown) in [
			(Ok(named("Bea")), Role::Status, SAVED, "people see “Bea”."),
			(refused, Role::Alert, RESERVED, "people see “Ada”."),
		] {
			set_clock(1_800_000_000_000);
			let owner = Owner::new();
			let here = owner.with(|| RwSignal::new(true));
			let (mut known, scope) = (Some(named("Ada")), slow_to_save(answer));
			let mut ui = tester(move || {
				if let Some(known) = known.take() {
					let own = query_scope::<GetCreatorName>();
					use_query_client().set_query_data(&own, GetCreatorName {}.into(), known);
				}
				if here.get() {
					form(scope.clone())
				} else {
					chrome::Body("Create")
				}
			});
			let visit = |ui: &mut WidgetTester| {
				for shown in [false, true] {
					here.set(shown);
					ui.pump();
					assert_eq!(ui.find(&field()).is_ok(), shown);
				}
			};
			ui.enter_text(&field(), "Bea").unwrap();
			ui.tap(&button(SAVE)).unwrap();
			visit(&mut ui);
			// It's still on its way, with what they typed.
			let waiting = ui.find(&button(SAVE)).unwrap();
			assert_eq!(ButtonState::of(&waiting), ButtonState::BUSY);
			assert_eq!(value(&ui), "Bea");
			assert!(ui.tree().contains("people see “Ada”."));
			assert!(!says(&ui, role, words));

			advance(Duration::from_secs(1));
			ui.pump();
			assert!(says(&ui, role, words), "{}", ui.tree());
			assert!(ui.tree().contains(shown), "{}", ui.tree());
			assert_eq!(value(&ui), "Bea");
			let ready = ui.find(&button(SAVE)).unwrap();
			assert_eq!(ButtonState::of(&ready), ButtonState::Ready);
			visit(&mut ui);
			assert!(!says(&ui, role, words), "that was the last visit");
		}
	}

	#[test]
	fn an_answer_after_signing_out_changes_nothing() {
		for answer in [
			Ok(named("Bea")),
			Err(FnError::Network("private diagnostic".into())),
		] {
			set_clock(1_800_000_000_000);
			let owner = Owner::new();
			let shared = crate::Shared::new();
			let session = shared.clone();
			let asked = Arc::new(Mutex::new(0));
			let count = asked.clone();
			let server = QueryScope::new(move |_: Args<GetCreatorName>| {
				*count.lock().unwrap() += 1;
				std::future::ready(Ok::<_, FnError>(named("Bea")))
			})
			.with_name(query_scope::<GetCreatorName>().name());
			let (mut known, scope) = (Some(named("Ada")), slow_to_save(answer));
			let screen = owner.clone();
			let render = move || {
				screen.cleanup();
				screen.with(|| {
					shared.provide();
					if let Some(known) = known.take() {
						let own = GetCreatorName {}.into();
						use_query_client().set_query_data(&server, own, known);
					}
					form(scope.clone())
				})
			};
			let mut ui = WidgetTester::new(render, 390.0, 1000.0).unwrap();
			ui.enter_text(&field(), "Bea").unwrap();
			ui.tap(&button(SAVE)).unwrap();
			let other = signed_in("00000000-0000-4000-8000-000000000001");
			owner.with(|| session.synchronize_session(Some(other)));
			ui.pump();
			advance(Duration::from_secs(60));
			ui.pump();
			assert!(!says(&ui, Role::Status, SAVED) && !says(&ui, Role::Alert, FAILED));
			assert_eq!(*asked.lock().unwrap(), 0, "nobody is left to read it for");
		}
	}

	#[test]
	fn pages_that_show_the_old_name_are_read_again() {
		let queries = Arc::new(Mutex::new(None));
		let known = queries.clone();
		let scope = MutationScope::new(|_: SetCreatorName| std::future::ready(Ok(named("Ada"))));
		let page = || GetAction {
			action_id: "river".into(),
		};
		let list = || ListAvailableActions {
			filter: crate::model::ActionFilter::All,
			latitude: None,
			longitude: None,
		};
		let mut ui = tester(move || {
			known.lock().unwrap().get_or_insert_with(|| {
				let client = use_query_client();
				let (own, action) = (query_scope::<GetCreatorName>(), query_scope::<GetAction>());
				client.set_query_data(&own, GetCreatorName {}.into(), named("Verily member"));
				client.set_query_data(&action, page().into(), any_action());
				let cards = query_scope::<ListAvailableActions>();
				client.set_query_data(&cards, list().into(), Vec::new());
				client
			});
			form(scope.clone())
		});
		ui.enter_text(&field(), "Ada").unwrap();
		ui.tap(&button(SAVE)).unwrap();
		settle();
		let client = queries.lock().unwrap().clone().unwrap();
		let action = client.get_query_state(&query_scope::<GetAction>(), &page().into());
		let cards = client.get_query_state(&query_scope::<ListAvailableActions>(), &list().into());
		assert!(action.unwrap().meta.is_invalidated);
		assert!(cards.unwrap().meta.is_invalidated);
	}

	#[test]
	fn two_quick_presses_send_one_name() {
		let (mut ui, sent) = form_of("Ada", vec![Ok(named("Bea"))]);
		assert_eq!(value(&ui), "Ada");
		ui.enter_text(&field(), "Bea").unwrap();
		let frame = ui.find(&button(SAVE)).unwrap().frame;
		let surface = ui.surface();
		let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
		let target = surface.hit_test(x, y).unwrap();
		for _ in 0..2 {
			surface.dispatch_event(target, &NativeEvent::Press);
		}
		ui.pump();
		settle();
		ui.pump();
		assert_eq!(*sent.lock().unwrap(), ["Bea"]);
	}

	#[test]
	fn a_name_that_cannot_be_saved_says_what_to_do_and_stays_in_the_field() {
		let refused = |code: &str| FnError::Invalid(code.into());
		let limited = FnError::Refused {
			status: 429,
			code: "rate_limited".into(),
			message: "private diagnostic".into(),
			retry_after: None,
		};
		for (error, words, in_field) in [
			(
				refused("nameRequired"),
				"Type the name you want people to see.",
				true,
			),
			(
				refused("nameTooLong"),
				"Keep the name to 80 characters or fewer.",
				true,
			),
			(
				refused("nameUnsafe"),
				"Part of that name can't be shown. Type it yourself instead of pasting it.",
				true,
			),
			(refused("nameReserved"), RESERVED, true),
			(
				limited,
				"That's a lot of changes in a short time. Wait a few minutes, then save it again.",
				false,
			),
			(FnError::Network("private diagnostic".into()), FAILED, false),
		] {
			let (mut ui, sent) = form_of("Ada", vec![Err(error), Ok(named("Bea"))]);
			ui.enter_text(&field(), "Bea").unwrap();
			ui.tap(&button(SAVE)).unwrap();
			settle();
			ui.pump();
			assert!(says(&ui, Role::Alert, words), "{}", ui.tree());
			assert_eq!(wrong(&ui, NAME).as_deref(), in_field.then_some(words));
			let place = |finder: &Finder| ui.find(finder).unwrap().frame.y;
			let below_button = place(&Finder::text(words)) > place(&button(SAVE));
			assert_eq!(below_button, !in_field, "{words}");
			// They may be somewhere else by now, so only the words come to them.
			assert!(Led::default().stays(&ui), "{words}");
			assert!(!ui.tree().contains("private diagnostic"));
			assert_eq!(value(&ui), "Bea");
			assert!(ui.tree().contains("people see “Ada”."));

			ui.tap(&button(SAVE)).unwrap();
			assert!(!says(&ui, Role::Alert, words), "that was the last try");
			settle();
			ui.pump();
			assert_eq!(sent.lock().unwrap().len(), 2);
			assert!(says(&ui, Role::Status, SAVED));
			assert_eq!(wrong(&ui, NAME), None);
		}
	}

	#[test]
	fn a_name_that_is_missing_or_too_long_is_not_sent() {
		let (mut ui, sent) = form_of("Verily member", vec![Ok(named("Ada"))]);
		let long = "é".repeat(LENGTH + 1);
		let mut last = None;
		for (name, words) in [
			("", "Type the name you want people to see."),
			("  ", "Type the name you want people to see."),
			(&long, "Keep the name to 80 characters or fewer."),
		] {
			ui.enter_text(&field(), name).unwrap();
			assert_eq!(wrong(&ui, NAME), None, "{name:?}: typing takes it away");
			ui.tap(&button(SAVE)).unwrap();
			assert_eq!(wrong(&ui, NAME).as_deref(), Some(words), "{name:?}");
			// The press leads there, and that alone makes a screen reader say it.
			let asked = ui.find(&field()).unwrap().props.focus_request;
			assert!(asked > last, "{name:?}");
			last = asked;
			assert!(!says(&ui, Role::Alert, words), "{name:?}");
			settle();
		}
		assert!(sent.lock().unwrap().is_empty());

		ui.enter_text(&field(), "é".repeat(LENGTH)).unwrap();
		ui.tap(&button(SAVE)).unwrap();
		settle();
		assert_eq!(sent.lock().unwrap().len(), 1);
	}

	#[test]
	fn settings_keeps_what_was_typed_but_not_an_old_answer() {
		let mut page = Visit::open(crate::Route::Settings, |client| {
			client.set_query_data(
				&query_scope::<GetCreatorName>(),
				GetCreatorName {}.into(),
				named("Ada"),
			);
		});
		page.write("Your public name", 0, "Bea");
		page.press(SAVE, 0);
		page.answer();
		assert_eq!(page.shows(FAILED), 1);
		page.leave();
		page.enter();
		assert_eq!(page.shows(FAILED), 0);
		assert_eq!(value(&page.ui), "Bea");
	}

	#[test]
	fn a_name_that_cannot_be_read_offers_to_try_again() {
		set_clock(1_800_000_000_000);
		let mut page = Visit::open(crate::Route::Settings, |_| {});
		assert_eq!(page.shows("Loading your name…"), 1);
		advance(Duration::from_secs(30));
		page.answer();
		assert_eq!(page.shows("We couldn't load your public name."), 1);
		assert!(page.ui.find(&field()).is_err());
	}
}
