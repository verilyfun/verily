//! One action, `/actions/:action`: what to do, where, the proof requirements,
//! and the reward already in escrow, then the way to start.

use std::time::Duration;

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryFilter;
use leptoskit::query::RefetchOptions;
use leptoskit::query::try_sleep;
use leptoskit::query::use_mutation;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_with;
use leptoskit::reactive::Executor;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
use leptoskit::rpc::client::mutation_scope;
use leptoskit_router::Route;
use verily_ink::sketches;
use verily_shared::Timestamp;

use crate::attempt;
use crate::availability;
use crate::chrome;
use crate::editor::make_copy;
use crate::escrow;
use crate::handoff;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ActionAvailability;
use crate::model::ActionDetail;
use crate::model::ActionUptake;
use crate::model::AttemptOpened;
use crate::model::AttemptStatus;
use crate::model::DraftBlock;
use crate::model::DraftRecurrence;
use crate::model::ProofNeed;
use crate::model::WinLimit;
use crate::ops::BeginAttempt;
use crate::ops::GetAction;
use crate::ops::ListAvailableActions;
use crate::routes::Capture;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::safety;
use crate::scroll;
use crate::state::query_scope;
use crate::state::visit_options;
use crate::step::Words;
use crate::theme;
use crate::theme::Role;

#[derive(Route, Clone, Debug, PartialEq)]
pub struct Action {
	pub action: String,
}

/// One action.
#[component]
pub fn Page(route: &Action, navigation: &Navigation) -> Element {
	page(route, navigation, mutation_scope::<BeginAttempt>())
}

fn page(
	route: &Action,
	navigation: &Navigation,
	scope: MutationScope<BeginAttempt, AttemptOpened, FnError>,
) -> Element {
	let l10n = use_l10n();
	let read = GetAction {
		action_id: route.action.clone(),
	};
	// What the line above Start says while nothing keeps Start off.
	let said = remember_keyed(&read.action_id, || None::<String>);
	// Whether a press waits for its answer. `begin` can't say, because a browser
	// makes it anew on every redraw. Nothing clears this after a success: that
	// opens the capture page, and the value goes when the person leaves this one.
	let starting = remember_keyed(&read.action_id, || false);
	let answered = ask_when_due(read.clone());
	let reward = escrow::CardState::new(&read.action_id);
	let actions = query_scope::<GetAction>();
	let read = Args::new(read);
	let options = visit_options(&actions, &read);
	let detail = use_query_with(actions, move || read.clone(), options);
	// It was withdrawn, or never was here. The query tries again a few times
	// before it calls that an error, but the first answer is clear enough.
	let gone = move || {
		let error = detail.error().or_else(|| detail.failure_reason());
		error.is_some_and(|error| availability::is_gone(&error))
	};
	let edit = navigation.clone();
	let navigation = navigation.clone();
	let begin = use_mutation(
		scope
			.with_on_success(move |args| {
				// Do's cards say how far the person got.
				drop(
					args.client
						.invalidate_scope(&query_scope::<ListAvailableActions>()),
				);
				let current = navigation.current();
				if matches!(&current, crate::Route::Action(route) if route.action == args.variables.action_id)
				{
					let next = crate::Route::Capture(Capture {
						attempt: args.data.attempt_id,
						requirement: args.data.requirement_id,
					});
					navigation.navigate(next);
				}
			})
			.with_on_error(move |args| {
				if matches!(
					args.error.message(),
					"actionUnavailable" | "appProofUnavailable" | "notFound"
				) {
					// It changed since this page loaded. Ask what is true now.
					let read = GetAction {
						action_id: args.variables.action_id,
					};
					drop(
						args.client
							.invalidate_query(&query_scope::<GetAction>(), &read.into()),
					);
				}
				// The page may be gone by now.
				let _ = said.try_set(Some(refusal(&args.error, &l10n)));
				let _ = starting.try_set(false);
			}),
	);
	View()
		.class(format!("{} {}", theme::PANE, theme::TYPE))
		.role(AriaRole::Main)
		.child(
			View()
				.class(theme::COLUMN)
				.child(Show(
					move || detail.is_pending() && !gone(),
					move || chrome::Loading(l10n.action_loading()).class("pt-6"),
				))
				.child(Show(
					// A page that has loaded stays as it is when asking again fails.
					move || detail.is_loading_error() && !gone(),
					move || {
						chrome::Failed(
							l10n.action_load_failed_title(),
							l10n.dialog_retry(),
							move || {
								detail.refetch();
							},
						)
					},
				))
				.child(Show(gone, move || {
					chrome::Heading(l10n.action_not_found_title(), None)
						.class("pt-6")
						.role(AriaRole::Alert)
				})),
		)
		.child(
			For(
				move || {
					let shown = detail.data().filter(|_| !gone());
					shown.into_iter().collect::<Vec<_>>()
				},
				|item: &ActionDetail| item.id.clone(),
				move |item| {
					answered();
					let now = availability::now();
					let id = item.id.clone();
					let blocked = availability::blocked(&item, now, &l10n);
					// Why it's off takes the place of what was said before, so a
					// refusal can't come back once it's on again.
					if blocked.is_some() {
						let opens = availability::state(&item) == ActionAvailability::NotYetOpen;
						said.set(opens.then(|| l10n.action_open_now().to_owned()));
					}
					let label = if item.mine.is_some() {
						l10n.me_attempt_continue()
					} else {
						l10n.action_start()
					};
					let start = if starting.get() {
						chrome::Waiting(label, true)
					} else {
						chrome::Primary::builder()
							.label(label)
							.disabled(blocked.is_some())
							.on_press(move || {
								if starting.get_untracked() {
									return;
								}
								// First, because a write redraws the page in a browser,
								// and that ends `begin`.
								begin.mutate(BeginAttempt {
									action_id: id.clone(),
								});
								starting.set(true);
								said.set(None);
							})
							.seed(chrome::seed_for(&item.id) + 17)
							.build()
					};
					let (status, start) = if is_finished(&item) {
						let again = attempt::dated(item.again_at.as_deref(), &l10n);
						let again = again.map(|date| l10n.action_again_at(&date));
						// Without a next time, a daily action says why.
						let daily = item.recurrence == Some(DraftRecurrence::Daily);
						(again.or(blocked.filter(|_| daily)), None)
					} else {
						// Start would begin an attempt that can't go on here.
						let start = match &blocked {
							None => handoff::instead_of_start(&item).unwrap_or(start),
							Some(_) => start,
						};
						let status = blocked.or_else(|| {
							if starting.get() {
								Some(l10n.action_starting().to_owned())
							} else {
								said.get()
							}
						});
						(status, Some(start))
					};
					details(item, now, &edit, reward, status, start)
				},
			)
			.class(theme::PANE),
		)
}

/// Whether the person has nothing left to do here in this period.
fn is_finished(item: &ActionDetail) -> bool {
	let mine = item.mine.as_ref();
	mine.is_some_and(|mine| {
		mine.status != AttemptStatus::CollectingEvidence || mine.waiting_for.is_some()
	})
}

/// What to call when an answer arrives. It asks the server again once the
/// action is due to open or close, for as long as the page is on screen and
/// the action is there.
///
/// The query's own refetch interval has one fixed length. This wait depends on
/// every answer.
fn ask_when_due(read: GetAction) -> impl Fn() + Clone + Send + Sync + 'static {
	// Timers stop while a phone sleeps, so look at its clock this often.
	const LOOK: Duration = Duration::from_secs(5);

	let asking = remember_keyed(&read.action_id, || false);
	let client = use_query_client();
	let args = Args::new(read);
	move || {
		if asking.get_untracked() {
			return;
		}
		asking.set(true);
		let (client, args) = (client.clone(), args.clone());
		Executor::spawn_local(async move {
			let scope = query_scope::<GetAction>();
			// The signal goes when the page does.
			while asking.try_get_untracked().is_some() {
				let known = client.get_query_state(&scope, &args);
				let Some(mut wait) = known.as_ref().and_then(availability::ask_again_in) else {
					asking.set(false);
					return;
				};
				if wait.is_zero() {
					let join = RefetchOptions {
						cancel_refetch: false,
					};
					client
						.refetch_queries_with(QueryFilter::key(&scope, &args), join)
						.await;
					wait = availability::SOONEST;
				}
				if try_sleep(wait.min(LOOK)).await.is_err() {
					return;
				}
			}
		});
	}
}

/// A refused start in plain words. Codes stay out of the page.
fn refusal(error: &FnError, l10n: &L10n) -> String {
	match error.message() {
		"actionUnavailable" | "appProofUnavailable" => l10n.action_start_unavailable(),
		"notFound" => l10n.action_not_found_title(),
		_ => l10n.error_generic(),
	}
	.to_owned()
}

fn details(
	item: ActionDetail,
	now: Timestamp,
	navigation: &Navigation,
	reward: escrow::CardState,
	status: Option<String>,
	start: Option<Element>,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	// The date can pass while the page is open.
	let state = availability::state(&item);
	let closed = state == ActionAvailability::Draft && availability::has_closed(&item, now);
	let blocked_by = if closed {
		Some(DraftBlock::Closed)
	} else {
		item.blocked_by
	};
	let finished = item
		.mine
		.clone()
		.filter(|_| is_finished(&item))
		.map(|mine| {
			// An App confirms all of an action, so there is no other proof.
			let proof = item.proofs.first().map(|proof| proof.id.clone());
			attempt::Done(mine, proof, navigation.clone())
		});
	let creator_panel = item.viewer_is_creator.then(|| {
		CreatorPanel(
			item.id.clone(),
			state,
			closed,
			item.uptake,
			navigation.clone(),
			seed + 19,
		)
	});
	let decisions = (item.viewer_is_creator
		&& availability::state(&item) == ActionAvailability::Held)
		.then(|| safety::SafetyDecisions(Some(item.id.clone())));
	let report = (!item.viewer_is_creator).then(|| safety::ReportAction(item.id.clone()));
	// An ended reward is no longer on offer, but its creator may still have money in it.
	let creator_reward = item
		.viewer_is_creator
		.then(|| {
			let funded_once = item.uptake.is_some_and(|uptake| uptake.payouts.is_some());
			escrow::card(reward, &item.id, item.funded || funded_once, seed + 23)
		})
		.flatten();
	let schedule = availability::schedule(&item, now, &l10n);
	let schedule = (!schedule.is_empty()).then(|| {
		View()
			.test_id("action-schedule")
			.class("flex-row flex-wrap gap-2 sm:gap-3")
			.children(schedule.into_iter().map(chrome::Label))
	});
	let creator = (!item.creator.trim().is_empty()).then(|| l10n.do_creator_by(&item.creator));
	let summary = item.summary.trim();
	let description = (!summary.is_empty() && !summary.eq_ignore_ascii_case(item.title.trim()))
		.then(|| chrome::Body(summary));
	let place = (!item.place_name.trim().is_empty() || item.radius_meters > 0).then(|| {
		View().class("grow shrink basis-72 min-w-0").child(Place(
			item.place_name,
			item.radius_meters,
			seed,
		))
	});
	let live = !item.proofs.is_empty() && item.proofs.iter().all(|proof| proof.live);
	let proofs = item
		.proofs
		.into_iter()
		.enumerate()
		.map(|(index, proof)| Proof(proof, index + 1));
	let requirements = chrome::Card(
		seed + 11,
		Fragment::new()
			.with(chrome::Title(if item.mine.is_some() {
				l10n.action_your_proof()
			} else {
				l10n.action_proof_heading()
			}))
			.with(
				View()
					.role(AriaRole::List)
					.class("gap-1 max-[360px]:flex-row max-[360px]:flex-wrap")
					.children(proofs),
			)
			.with(live.then(|| chrome::Muted(l10n.action_proof_intro()))),
	)
	.class("max-sm:p-3 max-[360px]:py-2 max-sm:gap-1");

	// Nothing may be left to say or do below the details.
	let divider = item.rewarded || status.is_some() || start.is_some();

	// On phones only the details scroll. On larger screens the footer flows
	// with the rest of the notebook, all in one scrolling column.
	let page = View()
		.class("flex-1 min-h-0 sm:overflow-scroll")
		.child(
			View()
				.test_id("action-details")
				.class("max-sm:flex-1 max-sm:min-h-0 max-sm:overflow-scroll sm:shrink-0")
				.child(
					View()
						.class(format!(
							"{} shrink-0 pt-2 gap-2 sm:pt-10 sm:gap-3",
							theme::COLUMN
						))
						.child(chrome::Heading(item.title, creator).class("max-sm:gap-1"))
						.children(finished)
						.children(creator_panel)
						.children(decisions)
						.children(creator_reward)
						.children(description)
						.children(schedule)
						.child(
							View()
								.class("flex-row flex-wrap items-start gap-2 sm:gap-3")
								.children(place)
								.child(
									View()
										.class("grow shrink basis-80 min-w-0")
										.child(requirements),
								),
						)
						.children(report),
				),
		)
		.child(
			View()
				.test_id("action-footer")
				.class(format!(
					"{} shrink-0 gap-2 pb-4 sm:gap-3 sm:pt-3 sm:pb-16",
					theme::COLUMN
				))
				.children(divider.then(|| {
					View()
						.test_id("action-divider")
						.aria_hidden(true)
						.class(format!(
							"sm:hidden h-px shrink-0 opacity-40 {}",
							verily_ink::tone_class("bg", verily_ink::MUTED_INK)
						))
				}))
				.children(item.rewarded.then(|| {
					Reward(
						item.reward_label,
						item.funded,
						blocked_by,
						item.payouts_remaining,
						item.win_limit,
						seed + 13,
					)
				}))
				.child(Start(status, start)),
		);
	scroll::own(page)
}

/// Start, with why it is off or was refused, or that it has come on, right
/// above it. The line is there while it is empty, because a screen reader only
/// speaks up when a line it already knows changes.
#[component]
fn Start(status: Option<String>, button: Option<Element>) -> Element {
	View()
		.class("w-full")
		.child(
			View()
				.test_id("action-start-reason")
				.role(AriaRole::Status)
				.children(status.map(|status| chrome::Body(status).class("pb-2"))),
		)
		.children(button)
}

/// Tells the creator what they are looking at and how it's going, with the way
/// to change it, or to read all of it once that's over.
#[component]
fn CreatorPanel(
	id: String,
	state: ActionAvailability,
	closed: bool,
	uptake: Option<ActionUptake>,
	navigation: Navigation,
	seed: i64,
) -> Element {
	let l10n = use_l10n();
	// Beside Start is the reason for every other state.
	let status = match state {
		// It may never go live. The date is with the schedule.
		ActionAvailability::Draft if closed => Some(l10n.action_creator_draft_closed()),
		ActionAvailability::Draft => Some(l10n.action_creator_draft()),
		ActionAvailability::Open => Some(l10n.action_creator_live()),
		_ => None,
	};
	// The line beside Start is for everybody, so it doesn't mention the App.
	let without_app = (state == ActionAvailability::AppUnavailable).then(|| {
		View()
			.class("gap-2")
			.child(chrome::Body(l10n.action_creator_app_unavailable()))
			.child(
				View().class(theme::ROW).child(
					chrome::Quiet::builder()
						.label(l10n.hub_copy())
						.on_press(make_copy(navigation.clone(), id.clone()))
						.seed(seed + 3)
						.build(),
				),
			)
	});
	// A draft that's held back can still be changed, too. Only what was published
	// has an uptake.
	let is_draft = match state {
		ActionAvailability::Draft => true,
		ActionAvailability::Held => uptake.is_none(),
		_ => false,
	};
	let details = if is_draft {
		l10n.hub_edit()
	} else {
		l10n.hub_details()
	};
	// Nobody else can open a draft, or an action that is under review.
	let link = match state {
		ActionAvailability::Draft | ActionAvailability::Held => None,
		_ => address(&id),
	};
	chrome::Card(
		seed,
		Fragment::new()
			.with(
				View()
					.class("flex-row flex-wrap items-center gap-2 sm:gap-3")
					.child(
						View()
							.class("grow shrink basis-48 min-w-0 gap-1")
							.child(chrome::Title(l10n.action_creator_title()))
							.children(status.map(chrome::Muted)),
					)
					.child(
						chrome::Quiet::builder()
							.label(details)
							.on_press(move || to_form(&navigation, id.clone()))
							.seed(seed + 1)
							.build(),
					),
			)
			.with(without_app)
			.with(uptake.map(|uptake| Uptake(uptake, state)))
			.with(
				link.map(|link| chrome::CopyLink(link, l10n.action_creator_copy_link(), seed + 2)),
			),
	)
	.class("max-sm:p-3")
}

/// Opens the form of `action`. When the page was opened from there, this goes back
/// to it and puts no second one on top. A browser doesn't tell where back leads, so
/// there it's always a new one.
fn to_form(navigation: &Navigation, action: String) {
	let form = crate::Route::from(EditAction { action });
	if navigation.previous().as_ref() == Some(&form) {
		navigation.back();
	} else {
		navigation.navigate(form);
	}
}

/// Where anyone can open this action. A phone build without a server has no
/// such address.
fn address(id: &str) -> Option<String> {
	use leptoskit_router::Routable as _;

	let origin = crate::routes::approve::request::page_origin()?;
	let page = crate::Route::Action(Action { action: id.into() });
	Some(format!("{origin}{}", page.href().as_str()))
}

/// Whether people take the action up: a line for each thing that has happened,
/// so a new action doesn't open on a row of zeroes. Counts, never who.
#[component]
fn Uptake(uptake: ActionUptake, state: ActionAvailability) -> Element {
	let l10n = use_l10n();
	let mut lines = Vec::new();
	if uptake.people_started > 0 {
		lines.push(l10n.action_uptake_started(uptake.people_started));
		if uptake.being_checked > 0 {
			lines.push(l10n.action_uptake_checking(uptake.being_checked));
		}
		lines.push(l10n.hub_verified_count(uptake.verified));
		if uptake.not_accepted > 0 {
			lines.push(l10n.action_uptake_not_accepted(uptake.not_accepted));
		}
	} else {
		// While nobody can start it, there's no news to wait for.
		let no_news = matches!(
			state,
			ActionAvailability::Closed
				| ActionAvailability::Full
				| ActionAvailability::Completed
				| ActionAvailability::AppUnavailable
		);
		let nobody = if no_news {
			l10n.hub_uptake_nobody()
		} else {
			l10n.action_uptake_nobody()
		};
		lines.push(nobody.to_owned());
	}
	// The creator can win one of their own rewards.
	if let Some(payouts) = uptake.payouts
		&& (uptake.people_started > 0 || payouts.taken > 0)
	{
		lines.push(l10n.action_uptake_rewards(payouts.total, payouts.taken));
	}
	View()
		.test_id("action-uptake")
		.role(AriaRole::List)
		.class("gap-1 sm:flex-row sm:flex-wrap sm:gap-x-4")
		.children(lines.into_iter().map(|line| {
			View()
				.test_id("action-uptake-line")
				.role(AriaRole::ListItem)
				.child(chrome::Label(line))
		}))
}

/// The place: a sketched map with the pin and the hatched radius, its name,
/// and how close to be. Coordinates are never shown.
#[component]
fn Place(name: String, radius_meters: i64, seed: i64) -> Element {
	let l10n = use_l10n();
	let radius = (radius_meters > 0).then(|| l10n.action_place_radius(radius_meters));
	// Both drawings are decorative inside a single labelled map.
	let map = radius.as_ref().map(|_| {
		View()
			.class("shrink-0")
			.role(AriaRole::Img)
			.aria_label(l10n.action_place_map_label(&name))
			.child(sketches::compact_place_map(seed).class("sm:hidden"))
			.child(sketches::place_map(seed).class("max-sm:hidden"))
	});
	chrome::RoleCard(
		Role::Place,
		seed + 1,
		Fragment::new().with(
			View()
				.class("flex flex-row-reverse sm:flex-col items-center gap-2 sm:gap-3")
				.child(
					View()
						.class("flex-row items-center gap-2 max-sm:flex-1 sm:w-full min-w-0")
						.children(radius.is_none().then(|| sketches::pin(24.0, seed + 3)))
						.child(
							View()
								.class("flex-1 min-w-0 gap-1")
								.child(chrome::Title(name))
								.children(radius.map(chrome::Body)),
						),
				)
				.children(Fragment::new().with(map)),
		),
	)
	.class("max-sm:p-3 max-[360px]:py-2")
}

/// Before the attempt these are instructions, in capture order, with what the
/// creator asks people to do for each.
#[component]
fn Proof(proof: ProofNeed, number: usize) -> Element {
	let l10n = use_l10n();
	let words = Words::new(&proof);
	let details: Vec<_> = words
		.goal
		.map(chrome::Body)
		.into_iter()
		.chain(words.instructions.into_iter().map(chrome::Muted))
		.chain(words.checked_for.map(chrome::Muted))
		.chain(words.length.map(chrome::Muted))
		.chain(words.word.map(chrome::Muted))
		.chain(words.placement.map(chrome::Muted))
		.collect();
	View()
		.role(AriaRole::ListItem)
		.class("flex-row gap-2 min-h-8 sm:min-h-11")
		.class(if details.is_empty() {
			"items-center"
		} else {
			"items-start pb-2"
		})
		// Short steps can share a line. Creator instructions keep the full measure.
		.class(if words.kind.is_some() || !details.is_empty() {
			"max-[360px]:w-full"
		} else {
			"max-[360px]:grow max-[360px]:basis-28"
		})
		.child(if proof.sent {
			View()
				.class("shrink-0")
				.role(AriaRole::Img)
				.aria_label(l10n.action_proof_state_sent())
				.child(sketches::tick(chrome::seed_for(&proof.id)))
		} else {
			View()
				.class(format!(
					"shrink-0 min-w-7 min-h-7 rounded-full items-center justify-center {}",
					theme::SOFT
				))
				.child(Text(number.to_string()).class(format!(
					"{} {}",
					theme::NUMERAL,
					theme::ink()
				)))
		})
		.child(
			View()
				.class("flex-1 min-w-0")
				.child(chrome::Body(words.title))
				.children(words.kind.map(chrome::Label))
				.children(details),
		)
}

/// What the reward pays, how many are left, and how often one person can win it.
/// Only a funded one is in escrow. The creator of a draft reads before that what
/// people will, and what's still to do. As long as something else keeps it from
/// going live, funding isn't next, and nobody can earn it.
#[component]
fn Reward(
	label: String,
	funded: bool,
	blocked_by: Option<DraftBlock>,
	remaining: Option<i64>,
	limit: Option<WinLimit>,
	seed: i64,
) -> Element {
	let l10n = use_l10n();
	let to_do = match blocked_by {
		None => Some(l10n.hub_reward_needs_funding()),
		Some(DraftBlock::RewardEnded) => Some(l10n.hub_draft_reward_ended()),
		Some(_) => None,
	};
	if label.trim().is_empty() {
		return chrome::Card(
			seed,
			Fragment::new()
				.with(chrome::Label(l10n.editor_reward_heading()))
				.with(to_do.map(chrome::Body)),
		);
	}
	let availability = match remaining {
		Some(count) if count >= 0 => l10n.reward_remaining(count),
		_ => l10n.action_reward_count_unknown().to_owned(),
	};
	let exhausted = remaining == Some(0);
	let capped = limit.is_some_and(|limit| limit.won >= limit.most);
	let limit = limit.map(|limit| {
		if capped {
			l10n.action_reward_cap_reached().to_owned()
		} else {
			l10n.action_reward_per_person(limit.most)
		}
	});
	let amount = if exhausted || !funded {
		label
	} else {
		l10n.reward_in_escrow(&label)
	};
	chrome::RoleCard(
		Role::Reward,
		seed,
		Fragment::new()
			.with(
				View()
					.class("flex-row items-center gap-2 sm:gap-3")
					.child(sketches::coin(28.0, seed + 1))
					.child(
						View()
							.class("flex-1 min-w-0")
							.child(Text(amount).class(format!(
								"text-lg leading-[1.2] {} {}",
								theme::NUMERAL,
								theme::ink()
							)))
							.child(chrome::Label(availability))
							.children(limit.filter(|_| !exhausted).map(chrome::Label)),
					),
			)
			// More proof earns this person nothing. A win that waits for a wallet says
			// so itself, on their attempt and under Me.
			.with(if funded {
				(blocked_by.is_none() && !exhausted && !capped)
					.then(|| chrome::Label(l10n.action_funded_proof_check()))
			} else {
				to_do.map(chrome::Label)
			}),
	)
	.class("gap-1 max-sm:px-3 max-sm:py-2")
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::{NativeEvent, NativeKind};
	use leptoskit::query::{QueryClient, QueryScope, use_query, use_query_client};
	use leptoskit::reactive::{Owner, RenderEffect};
	use leptoskit::remember::ScreenState;
	use leptoskit::rpc::client::Args;
	use leptoskit_testing::{Finder, WidgetTester};
	use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
	use std::sync::{Arc, Mutex};
	use std::time::Duration;

	use crate::handoff::Device;
	use crate::handoff::Phone;
	use crate::model::AppealStatus;
	use crate::model::AttemptRow;
	use crate::model::ModerationCaseRow;
	use crate::model::PayoutRow;
	use crate::model::PayoutStatus;
	use crate::model::PayoutsTaken;
	use crate::model::ProofKind;
	use crate::model::ProofReason;
	use crate::model::RewardAmount;
	use crate::model::RewardEscrowStage;
	use crate::model::RewardEscrowView;
	use crate::ops::GetRewardEscrow;
	use crate::ops::ListMyModerationCases;
	use crate::ops::ListMyPayouts;
	use crate::partner_test::ButtonState;
	use crate::partner_test::button;

	fn action() -> ActionDetail {
		ActionDetail {
			id: "river".into(),
			title: "Photograph the river from Westminster Bridge".into(),
			summary: "Stand on the bridge and take one photo of the river, upstream or down."
				.into(),
			creator: "Verily Field Notes".into(),
			place_name: "Westminster Bridge".into(),
			radius_meters: 150,
			proofs: vec![
				ProofNeed {
					id: "photo".into(),
					kind: ProofKind::Photo,
					title: "Photo".into(),
					live: true,
					instructions: None,
					sent: false,
					movement_kind: None,
					target_repetitions: None,
					motion: None,
					quick_check: None,
					recording: None,
					spoken_word: false,
				},
				ProofNeed {
					id: "place".into(),
					kind: ProofKind::Presence,
					title: " Be there ".into(),
					live: true,
					instructions: None,
					sent: false,
					movement_kind: None,
					target_repetitions: None,
					motion: None,
					quick_check: None,
					recording: None,
					spoken_word: false,
				},
			],
			rewarded: true,
			funded: true,
			reward_label: "2 USDC".into(),
			paused: false,
			payouts_remaining: Some(20),
			viewer_is_creator: false,
			availability: Some(ActionAvailability::Open),
			blocked_by: None,
			opens_at: None,
			closes_at: None,
			recurrence: Some(DraftRecurrence::Once),
			uptake: None,
			win_limit: None,
			mine: None,
			again_at: None,
		}
	}

	const REWARD_RULE: &str = "Accepted proof can earn a reward while rewards are left. To get paid, link a wallet under Me.";

	// Use the actual route so Back and the notebook insets consume their normal space.
	fn screen(item: ActionDetail) -> (WidgetTester, Navigation) {
		screen_with(item, || {})
	}

	/// The same page, with more answers from the server.
	fn screen_with(item: ActionDetail, seed: impl FnOnce()) -> (WidgetTester, Navigation) {
		crate::test_runtime::install();
		let navigation = Navigation::new(crate::Route::Do);
		navigation.navigate(Action {
			action: item.id.clone(),
		});
		let router = navigation.clone();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		owner.with(|| {
			shared.provide();
			answer(item);
			seed();
		});
		let tester = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &router))
			},
			320.0,
			700.0,
		)
		.unwrap();
		(tester, navigation)
	}

	#[test]
	fn phone_shows_both_steps_and_live_capture_above_the_reward_without_scrolling() {
		let (mut ui, _) = screen(action());
		for (width, height) in [(320.0, 700.0), (390.0, 844.0)] {
			ui.resize(width, height).unwrap();
			ui.pump();
			let details = ui.find(&Finder::test_id("action-details")).unwrap().frame;
			let footer = ui.find(&Finder::test_id("action-footer")).unwrap().frame;
			let live = ui
				.find(&Finder::text("Capture live in Verily."))
				.unwrap()
				.frame;
			for label in ["Photo", "Be there"] {
				let step = ui.find(&Finder::text(label)).unwrap().frame;
				assert!(
					details.y <= step.y && step.y + step.height <= live.y,
					"{step:?}"
				);
			}
			assert!(
				live.y + live.height <= details.y + details.height
					&& details.y + details.height <= footer.y,
				"{width}: {live:?} {details:?} {footer:?}"
			);
			let back = ui.find(&Finder::test_id("layout-back")).unwrap();
			assert_eq!(back.props.accessibility_label.as_deref(), Some("Back"));
			assert_eq!(
				back.props.aria().effective_role(back.kind),
				Some(AriaRole::Button)
			);
			assert!(back.props.enabled.unwrap_or(true));
			assert!(back.frame.width >= 44.0 && back.frame.height >= 44.0);
		}
	}

	#[test]
	fn phone_footer_stays_below_the_scroll_view_even_for_long_actions() {
		let (mut ui, navigation) = screen(ActionDetail {
			summary: "Read the tide times before you go. ".repeat(80),
			..action()
		});
		for (width, height) in [(320.0, 700.0), (390.0, 844.0)] {
			ui.resize(width, height).unwrap();
			ui.pump();
			let details = ui.find(&Finder::test_id("action-details")).unwrap();
			let footer = ui.find(&Finder::test_id("action-footer")).unwrap().frame;
			let amount = ui.find(&Finder::text("2 USDC · in escrow")).unwrap().frame;
			let remaining = ui.find(&Finder::text("20 rewards left")).unwrap().frame;
			let note = ui.find(&Finder::text(REWARD_RULE)).unwrap().frame;
			let start = ui
				.find(&Finder::aria_role(AriaRole::Button, "Start"))
				.unwrap()
				.frame;
			assert_eq!(details.kind, NativeKind::ScrollView);
			assert!(
				details.frame.height > 0.0 && details.frame.y + details.frame.height <= footer.y
			);
			assert!(footer.y <= amount.y && amount.y + amount.height <= remaining.y + 0.1);
			assert!(remaining.y + remaining.height <= note.y);
			assert!(note.y + note.height <= start.y);
			assert!(start.height >= 44.0 && start.width >= 44.0);
			assert!(
				(height - start.y - start.height - 16.0).abs() <= 1.0,
				"{start:?}"
			);
			for frame in [amount, remaining, note, start] {
				assert!(
					frame.x >= 16.0 && frame.x + frame.width <= width - 16.0,
					"{frame:?}"
				);
			}
		}
		ui.find(&Finder::text("Back")).unwrap();
		ui.tap(&Finder::test_id("layout-back")).unwrap();
		assert_eq!(navigation.current(), crate::Route::Do);
	}

	#[test]
	fn desktop_keeps_the_reward_and_start_in_the_same_column_as_the_details() {
		let (mut ui, _) = screen(action());
		ui.resize(1280.0, 900.0).unwrap();
		ui.pump();
		let details = ui.find(&Finder::test_id("action-details")).unwrap();
		let footer = ui.find(&Finder::test_id("action-footer")).unwrap().frame;
		let title = ui.find(&Finder::text(action().title)).unwrap().frame;
		let start = ui
			.find(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap()
			.frame;
		assert_eq!(details.kind, NativeKind::View);
		assert!((details.frame.y + details.frame.height - footer.y).abs() <= 1.0);
		assert!((title.x - start.x).abs() <= 1.0 && start.width <= 768.0);
		assert!(
			ui.find(&Finder::text("2 USDC · in escrow"))
				.unwrap()
				.frame
				.y
				< start.y
		);
		assert!(start.y + start.height < 900.0 - 64.0);
	}

	#[test]
	fn numbered_steps_and_action_copy_show_each_label_once() {
		let mut item = action();
		item.summary.clone_from(&item.title);
		item.proofs.push(ProofNeed {
			id: "note".into(),
			title: "Describe the weather".into(),
			kind: ProofKind::Note,
			live: false,
			instructions: None,
			sent: false,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			quick_check: None,
			recording: None,
			spoken_word: false,
		});
		let (mut ui, _) = screen(item);
		ui.resize(390.0, 844.0).unwrap();
		ui.pump();
		let text = |label: &str| ui.find(&Finder::text(label)).unwrap().frame;
		text(&action().title);
		assert!(text("1").y < text("2").y && text("2").y < text("3").y);
		assert!(text("Photo").y < text("Be there").y);
		assert!(text("Be there").y < text("Describe the weather").y);
		assert!(text("Describe the weather").y < text("Written note").y);
		assert!(!ui.tree().contains("Capture live in Verily."));
	}

	#[test]
	fn a_counted_movement_says_how_many_and_where_the_phone_goes() {
		let mut item = action();
		item.proofs.truncate(1);
		item.proofs[0].kind = ProofKind::Video;
		item.proofs[0].title = "10 squats".into();
		item.proofs[0].movement_kind = Some("squats".into());
		item.proofs[0].target_repetitions = Some(10);
		let guide = "Side view · keep your hips, knees and ankles in frame";
		let (ui, _) = screen(item.clone());
		// The creator already named the target, so it isn't said twice.
		for text in ["10 squats", "Reps on camera", guide] {
			assert_eq!(ui.find_all(&Finder::text(text)).len(), 1, "{text}");
		}
		item.proofs[0].title = "Warm up".into();
		let (ui, _) = screen(item);
		for text in ["Warm up", "Reps on camera", "10 squats", guide] {
			assert_eq!(ui.find_all(&Finder::text(text)).len(), 1, "{text}");
		}
	}

	#[test]
	fn a_step_says_how_to_move_the_phone() {
		use crate::model::PhoneMotion;
		let mut item = action();
		item.proofs[1].kind = ProofKind::Movement;
		for (motion, says) in [
			(
				PhoneMotion::Stillness { seconds: 5 },
				"Hold the phone steady for 5 seconds",
			),
			(
				PhoneMotion::Rotation { repetitions: 3 },
				"Turn the phone 3 full circles, like a steering wheel",
			),
			(
				PhoneMotion::Rotation { repetitions: 1 },
				"Turn the phone one full circle, like a steering wheel",
			),
		] {
			item.proofs[1].motion = Some(motion);
			let (mut ui, _) = screen(item.clone());
			ui.resize(390.0, 844.0).unwrap();
			ui.pump();
			assert_eq!(ui.find_all(&Finder::text(says)).len(), 1, "{says}");
		}
	}

	#[test]
	fn a_step_says_how_long_to_record_and_that_there_is_a_word_to_say() {
		use crate::model::RecordingLimits;
		let word = "Verily gives you a word to say while you record";
		for (min_seconds, max_seconds, line) in [
			(20, 60, Some("Record 20 to 60 seconds")),
			(20, 300, Some("Record at least 20 seconds")),
			(3, 60, Some("Record at most 60 seconds")),
			// It stops by itself at the longest.
			(20, 20, Some("Record at least 20 seconds")),
			(3, 3, Some("Record at least 3 seconds")),
			(1, 1, Some("Record at least 1 second")),
			// Every recording starts with these.
			(3, 300, None),
			(1, 300, None),
		] {
			for spoken_word in [true, false] {
				let mut item = action();
				item.proofs.truncate(1);
				item.proofs[0].kind = ProofKind::Audio;
				item.proofs[0].recording = Some(RecordingLimits {
					min_seconds,
					max_seconds,
				});
				item.proofs[0].spoken_word = spoken_word;
				let (ui, _) = screen(item);
				let tree = ui.tree();
				let lines = tree.matches("\"Record ").count();
				assert_eq!(lines, usize::from(line.is_some()), "{tree}");
				assert!(line.is_none_or(|line| tree.contains(line)), "{tree}");
				assert_eq!(tree.contains(word), spoken_word, "{tree}");
			}
		}
	}

	#[test]
	fn a_step_says_what_its_quick_check_looks_for() {
		use crate::model::QuickCheckFor;
		use crate::model::QuickTask;
		for (task, label, line) in [
			(
				QuickTask::Gesture,
				"Thumb_Up",
				"Verily checks for “Thumbs up” after you finish",
			),
			// A newer server can name something that this app has no words for.
			(
				QuickTask::Sound,
				"Tuba_solo",
				"Verily listens for “Tuba solo” after you finish",
			),
		] {
			let mut item = action();
			item.proofs[0].quick_check = Some(QuickCheckFor {
				task,
				label: label.into(),
			});
			let (ui, _) = screen(item);
			assert_eq!(ui.find_all(&Finder::text(line)).len(), 1, "{}", ui.tree());
		}
	}

	#[test]
	fn phone_distinguishes_a_last_reward_from_an_empty_or_unknown_pool() {
		for (payouts_remaining, status) in [
			(Some(1), "1 reward left"),
			(Some(0), "No rewards left"),
			(None, "Reward count unavailable"),
			(Some(-1), "Reward count unavailable"),
		] {
			let (ui, _) = screen(ActionDetail {
				payouts_remaining,
				..action()
			});
			let live = ui
				.find(&Finder::text("Capture live in Verily."))
				.unwrap()
				.frame;
			let footer = ui.find(&Finder::test_id("action-footer")).unwrap().frame;
			let count = ui.find(&Finder::text(status)).unwrap().frame;
			let start = ui
				.find(&Finder::aria_role(AriaRole::Button, "Start"))
				.unwrap()
				.frame;
			assert!(live.y + live.height <= footer.y && footer.y <= count.y);
			assert!(count.x >= 16.0 && count.x + count.width <= 304.0);
			assert!(count.y + count.height <= start.y && start.y + start.height <= 700.0);
			assert!(start.height >= 44.0 && start.width >= 44.0);
			let exhausted = payouts_remaining == Some(0);
			let tree = ui.tree();
			assert_eq!(tree.contains(REWARD_RULE), !exhausted);
			assert_eq!(tree.contains("in escrow"), !exhausted);
			assert!(tree.contains("2 USDC"));
		}
	}

	/// It's the same card as people will see, but nothing is in escrow yet.
	#[test]
	fn the_creator_of_a_draft_sees_its_reward_before_it_is_funded() {
		let draft = ActionDetail {
			funded: false,
			win_limit: Some(WinLimit { won: 0, most: 1 }),
			..creators(ActionAvailability::Draft, None)
		};
		let (ui, _) = screen(draft.clone());
		for line in [
			"2 USDC",
			"20 rewards left",
			"One reward per person",
			"The reward needs funding before this action can go live.",
		] {
			assert_eq!(ui.find_all(&Finder::text(line)).len(), 1, "{line}");
		}
		let (tree, start) = (ui.tree(), ui.find(&button("Start")).unwrap().frame);
		assert!(!tree.contains("in escrow") && !tree.contains(REWARD_RULE));
		// On a small phone, too.
		assert!(start.y + start.height <= 700.0);

		// Once it's funded, that's all that changes.
		let (ui, _) = screen(ActionDetail {
			funded: true,
			..draft
		});
		for line in ["2 USDC · in escrow", "20 rewards left", REWARD_RULE] {
			assert_eq!(ui.find_all(&Finder::text(line)).len(), 1, "{line}");
		}
		assert!(!ui.tree().contains("needs funding"));
	}

	/// Neither funding it nor sending proof leads anywhere then.
	#[test]
	fn the_reward_of_a_draft_that_cannot_go_live_promises_nothing() {
		const ENDED: &str =
			"Its reward's end date has passed. Choose a later one before you fund it.";
		let past = Some("2020-01-31T23:59:00Z");
		let ended = Some(DraftBlock::RewardEnded);
		for (state, funded, blocked_by, closes_at, says) in [
			// The server may not have said so yet.
			(ActionAvailability::Draft, false, None, past, None),
			(ActionAvailability::Draft, true, None, past, None),
			(ActionAvailability::Draft, false, ended, None, Some(ENDED)),
			(ActionAvailability::Draft, false, ended, past, None),
			(ActionAvailability::Held, false, ended, None, Some(ENDED)),
			(
				ActionAvailability::Held,
				true,
				Some(DraftBlock::Closed),
				past,
				None,
			),
			(
				ActionAvailability::Draft,
				false,
				Some(DraftBlock::FundingUnsettled),
				None,
				None,
			),
			(
				ActionAvailability::Draft,
				true,
				Some(DraftBlock::AppUnavailableLocked),
				None,
				None,
			),
		] {
			let (ui, _) = screen(ActionDetail {
				funded,
				blocked_by,
				closes_at: closes_at.map(str::to_owned),
				..creators(state, None)
			});
			let case = format!("{state:?} {funded} {blocked_by:?} {closes_at:?}");
			let tree = ui.tree();
			assert!(tree.contains("2 USDC") && tree.contains("20 rewards left"));
			assert!(!tree.contains("needs funding"), "{case}");
			assert!(!tree.contains(REWARD_RULE), "{case}");
			assert_eq!(tree.contains(ENDED), says.is_some(), "{case}");
			let start = ui.find(&button("Start")).unwrap().frame;
			assert!(start.y + start.height <= 700.0, "{case}");
		}
	}

	#[test]
	fn only_a_funded_amount_gets_escrow_and_wallet_copy() {
		// An older server doesn't say what a reward pays before it's funded.
		for (rewarded, funded, label) in [
			(false, false, "2 USDC"),
			(true, false, ""),
			(true, true, " "),
		] {
			let (ui, _) = screen(ActionDetail {
				rewarded,
				funded,
				reward_label: label.into(),
				..action()
			});
			let tree = ui.tree();
			assert!(!tree.contains("in escrow") && !tree.contains(REWARD_RULE));
			assert!(!tree.contains("rewards left"));
			assert_eq!(tree.contains("needs funding"), rewarded);
			assert!(tree.contains("Capture live in Verily."));
			assert!(
				ui.find(&Finder::aria_role(AriaRole::Button, "Start"))
					.is_ok()
			);
		}
	}

	/// What the server answers for this action from now on.
	fn answer(item: ActionDetail) {
		answer_from(&query_scope::<GetAction>(), item);
	}

	/// The same, when the page asks `server` for later answers.
	fn answer_from(
		server: &QueryScope<Args<GetAction>, ActionDetail, FnError>,
		item: ActionDetail,
	) {
		let action_id = item.id.clone();
		use_query_client().set_query_data(server, GetAction { action_id }.into(), item);
	}

	/// The page as a browser shows it. A write redraws it at once, even halfway
	/// through a press. What it remembers outlives that, but not the visit.
	fn visit(
		navigation: &Navigation,
		begin: MutationScope<BeginAttempt, AttemptOpened, FnError>,
		answer: impl FnOnce(),
	) -> (WidgetTester, QueryClient) {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = crate::Shared::new();
		let (state, client) = owner.with(|| {
			shared.provide();
			answer();
			(ScreenState::new(), use_query_client())
		});
		let navigation = navigation.clone();
		let draw = Arc::new(move || {
			owner.cleanup();
			owner.with(|| {
				shared.provide();
				state.provide();
				state.build(|| {
					let mut shown = match navigation.current() {
						crate::Route::Action(route) => page(&route, &navigation, begin.clone()),
						_ => View(),
					};
					shown.expand_regions();
					shown
				})
			})
		});
		let browser = Owner::new();
		let redraw = draw.clone();
		browser.with(|| RenderEffect::new(move |_| drop(redraw())));
		let ui = WidgetTester::new(
			move || {
				// The effect runs for as long as its owner lives.
				let _ = &browser;
				draw()
			},
			320.0,
			700.0,
		)
		.unwrap();
		(ui, client)
	}

	/// What a screen reader is told about Start.
	fn status(ui: &WidgetTester) -> String {
		let line = ui.find(&Finder::test_id("action-start-reason")).unwrap();
		line.props.aria().live_text.clone().unwrap()
	}

	fn start(ui: &WidgetTester) -> leptoskit_testing::Widget {
		ui.find(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap()
	}

	fn enabled(ui: &WidgetTester) -> bool {
		ButtonState::of(&start(ui)) == ButtonState::Ready
	}

	/// Start is on the screen, below the scrolling details.
	fn assert_start_is_on_screen(ui: &WidgetTester, height: f32) {
		let details = ui.find(&Finder::test_id("action-details")).unwrap().frame;
		let footer = ui.find(&Finder::test_id("action-footer")).unwrap().frame;
		let start = start(ui).frame;
		assert!(details.height > 0.0, "{details:?}");
		assert!(details.y + details.height <= footer.y + 0.1);
		assert!(start.height >= 44.0 && start.x >= 16.0);
		assert!(start.y + start.height <= height, "{start:?} in {height}");
	}

	#[test]
	fn each_proof_shows_what_people_do_for_it() {
		let mut item = action();
		item.proofs[0].instructions =
			Some("Stand in the middle.\n\n Keep the water in view. ".into());
		item.proofs[1].instructions = Some("Share your location on the bridge.".into());
		let (mut ui, _) = screen(item);
		assert_start_is_on_screen(&ui, 700.0);
		assert!(enabled(&ui));
		// Tall enough to see every step without scrolling.
		ui.resize(390.0, 1200.0).unwrap();
		ui.pump();
		let y = |label: &str| ui.find(&Finder::text(label)).unwrap().frame.y;
		let order = [
			"Photo",
			"Stand in the middle.",
			"Keep the water in view.",
			"Be there",
			"Share your location on the bridge.",
		]
		.map(y);
		assert!(order.is_sorted(), "{order:?}");
	}

	#[test]
	fn anyone_but_the_creator_can_report_an_action() {
		let report = Finder::aria_role(AriaRole::Button, "Report this action");
		let (mut ui, _) = screen(action());
		ui.resize(390.0, 1600.0).unwrap();
		ui.pump();
		ui.tap(&report).unwrap();
		ui.pump();
		assert_eq!(
			ui.find_all(&Finder::text("What's wrong with this action?"))
				.len(),
			1
		);
		let (ui, _) = screen(ActionDetail {
			viewer_is_creator: true,
			..action()
		});
		assert_eq!(ui.find_all(&report).len(), 0);
	}

	#[test]
	fn a_held_action_shows_its_creator_the_decision() {
		const HOLD: &str = "We put this on hold for safety.";
		for (held, status, decision) in [
			(true, "held", HOLD),
			(true, "removed", "We removed this for safety."),
			(false, "held", HOLD),
		] {
			let mut item = action();
			item.viewer_is_creator = true;
			item.availability = Some(if held {
				ActionAvailability::Held
			} else {
				ActionAvailability::Open
			});
			let (mut ui, _) = screen_with(item, || {
				use_query_client().set_query_data(
					&query_scope::<ListMyModerationCases>(),
					ListMyModerationCases {
						about: Some("river".into()),
					}
					.into(),
					vec![ModerationCaseRow {
						id: "case".into(),
						target_kind: "action".into(),
						target_id: "river".into(),
						reason: "privacy".into(),
						status: status.into(),
						notes: None,
						held: true,
						can_appeal: true,
						owned: true,
						title: Some("River".into()),
					}],
				);
			});
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			for text in [
				"We've hidden this action for safety, so nobody can start it.",
				decision,
				"Reported for: Privacy",
			] {
				assert_eq!(
					ui.find_all(&Finder::text(text)).len(),
					usize::from(held),
					"{status} {text}"
				);
			}
		}
	}

	#[test]
	fn instructions_that_only_repeat_the_title_are_not_shown_twice() {
		let mut item = action();
		item.proofs[1].instructions = Some("Be there".into());
		let (ui, _) = screen(item);
		assert_eq!(ui.find_all(&Finder::text("Be there")).len(), 1);
	}

	#[test]
	fn a_small_phone_keeps_start_on_screen_under_the_longest_instructions() {
		let long = "Walk to the gate and wait. ".repeat(37);
		assert!(long.len() > 990);
		let mut item = action();
		for proof in &mut item.proofs {
			proof.instructions = Some(long.clone());
		}
		item.viewer_is_creator = true;
		item.uptake = Some(ActionUptake {
			people_started: 5,
			being_checked: 2,
			verified: 12,
			not_accepted: 3,
			payouts: Some(PayoutsTaken {
				taken: 4,
				total: 10,
			}),
		});
		item.closes_at = Some("2999-01-03T18:30:00+00:00".into());
		item.recurrence = Some(DraftRecurrence::Daily);
		for availability in [
			ActionAvailability::Open,
			ActionAvailability::Full,
			ActionAvailability::Held,
		] {
			item.availability = Some(availability);
			let (mut ui, _) = screen(item.clone());
			for (width, height) in [(320.0, 700.0), (320.0, 568.0)] {
				ui.resize(width, height).unwrap();
				ui.pump();
				assert_start_is_on_screen(&ui, height);
			}
			// The whole text is there to scroll to, wrapped inside the gutters.
			ui.resize(320.0, 5000.0).unwrap();
			ui.pump();
			let steps = ui.find_all(&Finder::text(long.trim()));
			assert_eq!(steps.len(), 2);
			for step in steps {
				let frame = step.frame;
				assert!(
					frame.x >= 16.0 && frame.x + frame.width <= 304.0 && frame.height > 400.0,
					"{frame:?}"
				);
			}
		}
	}

	#[test]
	fn start_is_off_with_the_reason_beside_it_while_the_server_would_refuse() {
		let own_app = ProofNeed {
			id: "app".into(),
			kind: ProofKind::App,
			title: "Trail club".into(),
			live: false,
			instructions: None,
			sent: false,
			movement_kind: None,
			target_repetitions: None,
			motion: None,
			quick_check: None,
			recording: None,
			spoken_word: false,
		};
		for (availability, creator, proof, reason) in [
			(
				ActionAvailability::NotYetOpen,
				false,
				None,
				"Opens 3 January 2999, 09:00 UTC",
			),
			(
				ActionAvailability::Closed,
				false,
				None,
				"Closed 5 January 2999, 18:30 UTC",
			),
			(
				ActionAvailability::Full,
				false,
				None,
				"Everyone this action could take has already finished it.",
			),
			(
				ActionAvailability::Paused,
				false,
				None,
				"It's paused, so nobody can start it.",
			),
			(ActionAvailability::Completed, false, None, "It's finished."),
			(
				ActionAvailability::Draft,
				true,
				None,
				"Publish it first, then you can start it.",
			),
			(
				ActionAvailability::Held,
				true,
				None,
				"We've hidden this action for safety, so nobody can start it.",
			),
			(
				ActionAvailability::AppUnavailable,
				false,
				Some(own_app.clone()),
				"This action can't be started right now.",
			),
			(
				ActionAvailability::AppUnavailable,
				true,
				Some(own_app.clone()),
				"This action can't be started right now.",
			),
			(
				ActionAvailability::Open,
				true,
				Some(own_app),
				"Your App can't confirm you, so you can't do this one yourself.",
			),
		] {
			let mut item = action();
			item.availability = Some(availability);
			item.viewer_is_creator = creator;
			item.proofs.extend(proof);
			item.opens_at = Some("2999-01-03T09:00:00+00:00".into());
			item.closes_at = Some("2999-01-05T18:30:00+00:00".into());
			let (ui, navigation) = screen(item);
			assert_eq!(
				ButtonState::of(&start(&ui)),
				ButtonState::Disabled,
				"{availability:?}"
			);
			// Only true while other people can open it.
			let live = creator && availability == ActionAvailability::Open;
			assert_eq!(ui.tree().contains("It's live."), live, "{availability:?}");
			let beside = ui
				.find(&Finder::test_id("action-start-reason"))
				.unwrap()
				.frame;
			let text = ui.find(&Finder::text(reason)).unwrap().frame;
			let start = start(&ui).frame;
			assert!(beside.y <= text.y && text.y + text.height <= start.y);
			assert!(start.y - (beside.y + beside.height) <= 16.0);
			assert_start_is_on_screen(&ui, 700.0);
			assert_eq!(
				navigation.current(),
				crate::Route::Action(Action {
					action: "river".into()
				})
			);
		}
	}

	#[test]
	fn an_open_action_says_until_when_and_how_often_only_if_it_has_limits() {
		let (ui, _) = screen(action());
		assert!(ui.find_all(&Finder::test_id("action-schedule")).is_empty());
		assert!(
			ui.find_all(&Finder::test_id("action-start-reason"))
				.is_empty()
		);
		assert!(!ui.tree().contains("UTC"));

		let (ui, _) = screen(ActionDetail {
			closes_at: Some("2999-01-05T18:30:00+00:00".into()),
			recurrence: Some(DraftRecurrence::Daily),
			..action()
		});
		ui.find(&Finder::text("Open until 5 January 2999, 18:30 UTC"))
			.unwrap();
		ui.find(&Finder::text("Once a day")).unwrap();
		assert!(enabled(&ui));
	}

	#[test]
	fn dates_turn_into_the_persons_own_time_once_the_zone_is_known() {
		let item = ActionDetail {
			availability: Some(ActionAvailability::NotYetOpen),
			opens_at: Some("2999-01-03T23:30:00+00:00".into()),
			closes_at: Some("2999-01-05T18:30:00+00:00".into()),
			..action()
		};
		let (mut ui, _) = screen(item);
		let shows = |ui: &WidgetTester, texts: [&str; 2]| {
			for text in texts {
				ui.find(&Finder::text(text)).unwrap();
			}
		};
		shows(
			&ui,
			[
				"Opens 3 January 2999, 23:30 UTC",
				"Closes 5 January 2999, 18:30 UTC",
			],
		);
		let _here = crate::zone::somewhere::set_zone("Africa/Lagos");
		ui.pump();
		shows(
			&ui,
			[
				"Opens 4 January 2999, 00:30",
				"Closes 5 January 2999, 19:30",
			],
		);
		assert!(!ui.tree().contains("UTC"));
	}

	#[test]
	fn the_creator_sees_whose_it_is_and_can_edit_a_draft_or_read_its_details() {
		let [over, ahead] = ["2020-01-31T23:59:00Z", "2999-01-31T23:59:00Z"].map(Some);
		let seen = "This is what people will see once it's live. For now, only you can see it.";
		for (availability, closes, status, opens) in [
			(ActionAvailability::Draft, None, seen, "Edit"),
			(ActionAvailability::Draft, ahead, seen, "Edit"),
			// It can't go live like this, and once it's funded it never can.
			(
				ActionAvailability::Draft,
				over,
				"Only you can see this draft.",
				"Edit",
			),
			(
				ActionAvailability::Open,
				ahead,
				"It's live. This is what people see.",
				"Details",
			),
		] {
			let (mut ui, navigation) = screen(ActionDetail {
				closes_at: closes.map(str::to_owned),
				..creators(availability, None)
			});
			ui.find(&Finder::text("This is your action")).unwrap();
			ui.find(&Finder::text(status)).unwrap();
			// The server lets a creator try their own live action.
			assert_eq!(enabled(&ui), availability == ActionAvailability::Open);
			ui.tap(&button(opens)).unwrap();
			assert_eq!(
				navigation.current(),
				crate::Route::EditAction(EditAction {
					action: "river".into()
				})
			);
		}
		let (ui, _) = screen(action());
		assert!(!ui.tree().contains("This is your action"));
		assert_eq!(edits_or_details(&ui), [0, 0]);
	}

	/// Whoever came from the form is back in it, and whoever came from somewhere else
	/// can go back there from the form.
	#[test]
	fn edit_leads_back_to_the_form_that_led_here() {
		let form = |action: &str| EditAction {
			action: action.into(),
		};
		let page = Action {
			action: "river".into(),
		};
		for (from, before) in [
			(form("river").into(), crate::Route::Create),
			(form("bridge").into(), page.clone().into()),
			(crate::Route::NewAction, page.clone().into()),
		] {
			let navigation = Navigation::new(crate::Route::Create);
			navigation.navigate(from);
			navigation.navigate(page.clone());
			let (mut ui, _) = visit(&navigation, mutation_scope::<BeginAttempt>(), || {
				answer(creators(ActionAvailability::Draft, None));
			});
			ui.tap(&button("Edit")).unwrap();
			assert_eq!(navigation.current(), form("river").into());
			assert!(navigation.back());
			assert_eq!(navigation.current(), before);
		}
	}

	/// How often the page has "Edit" and "Details".
	fn edits_or_details(ui: &WidgetTester) -> [usize; 2] {
		["Edit", "Details"].map(|name| ui.find_all(&button(name)).len())
	}

	/// Under Create, the same action has the same button.
	#[test]
	fn nothing_that_was_published_offers_to_be_edited() {
		use ActionAvailability::{
			AppUnavailable, Closed, Completed, Draft, Full, Held, NotYetOpen, Open, Paused,
		};
		let published = Some(ActionUptake::default());
		for (state, uptake, offers) in [
			(Draft, None, [1, 0]),
			// Its creator can still change it while it's under review.
			(Held, None, [1, 0]),
			(Held, published, [0, 1]),
			(NotYetOpen, published, [0, 1]),
			(Open, published, [0, 1]),
			(Paused, published, [0, 1]),
			(AppUnavailable, published, [0, 1]),
			(Closed, published, [0, 1]),
			(Full, published, [0, 1]),
			(Completed, published, [0, 1]),
		] {
			let (ui, _) = screen(creators(state, uptake));
			assert_eq!(edits_or_details(&ui), offers, "{state:?}, {uptake:?}");
		}
	}

	/// Every way to copy the page's address.
	fn copy_links(ui: &WidgetTester) -> usize {
		ui.find_all(&Finder::aria_role(AriaRole::Button, "Copy link"))
			.len()
	}

	#[test]
	fn a_creator_copies_the_address_of_their_live_action() {
		crate::partner_test::serve_from("https://app.example.com");
		let (mut ui, navigation) = screen(creators(ActionAvailability::Open, None));
		ui.tap(&Finder::aria_role(AriaRole::Button, "Copy link"))
			.unwrap();
		crate::test_runtime::settle();
		let link = crate::partner_test::copied().unwrap();
		assert_eq!(link, "https://app.example.com/actions/river");
		// Whoever opens it comes to this page.
		let path = link.strip_prefix("https://app.example.com").unwrap();
		assert_eq!(crate::initial_route(path), navigation.current());
	}

	#[test]
	fn a_link_that_did_not_copy_is_written_out_in_full() {
		crate::partner_test::serve_from("https://app.example.com");
		let id = "0198a1b2-6c3d-7e4f-8a90-b1c2d3e4f506";
		let navigation = Navigation::new(Action { action: id.into() });
		let (mut ui, _) = visit(&navigation, mutation_scope::<BeginAttempt>(), || {
			answer(ActionDetail {
				id: id.into(),
				..creators(ActionAvailability::Open, None)
			});
		});
		assert!(!ui.tree().contains("https://"));
		// A test has no clipboard, so this fails.
		ui.tap(&Finder::aria_role(AriaRole::Button, "Copy link"))
			.unwrap();
		crate::test_runtime::settle();
		let words = format!("That didn't copy. The link is https://app.example.com/actions/{id}");
		for width in [320.0, 390.0] {
			ui.resize(width, 1400.0).unwrap();
			ui.pump();
			let place = ui.find(&Finder::text(&words)).unwrap().frame;
			assert!(
				place.x >= 28.0 && place.x + place.width <= width - 28.0,
				"{width}: {place:?}"
			);
		}
	}

	#[test]
	fn only_the_creator_reads_that_their_app_cannot_confirm_and_can_copy_it() {
		const WHY: &str = "Nobody can start it, because its App can't confirm it. Check the App under Your Apps, or make a copy with another App or proof.";
		let copy = || button("Make a copy");
		for state in [
			ActionAvailability::Draft,
			ActionAvailability::NotYetOpen,
			ActionAvailability::Open,
			ActionAvailability::Paused,
			ActionAvailability::Closed,
			ActionAvailability::Held,
			ActionAvailability::AppUnavailable,
		] {
			let (ui, _) = screen(creators(state, None));
			let shown = usize::from(state == ActionAvailability::AppUnavailable);
			assert_eq!(ui.find_all(&Finder::text(WHY)).len(), shown, "{state:?}");
			assert_eq!(ui.find_all(&copy()).len(), shown, "{state:?}");
		}

		let (mut ui, navigation) = screen(creators(ActionAvailability::AppUnavailable, None));
		for width in [320.0, 390.0, 1200.0] {
			ui.resize(width, 1400.0).unwrap();
			ui.pump();
			let why = ui.find(&Finder::text(WHY)).unwrap().frame;
			let press = ui.find(&copy()).unwrap().frame;
			assert!(why.y + why.height <= press.y && press.height >= 44.0);
			assert!(why.x >= 28.0 && why.x + why.width <= width - 28.0);
		}
		ui.tap(&copy()).unwrap();
		let copied = crate::CopyAction {
			action: "river".into(),
		};
		assert_eq!(navigation.current(), copied.into());

		let (ui, _) = screen(ActionDetail {
			availability: Some(ActionAvailability::AppUnavailable),
			..action()
		});
		assert_eq!(status(&ui), "This action can't be started right now.");
		assert!(!ui.tree().contains("App"), "{}", ui.tree());
		assert!(ui.find_all(&copy()).is_empty());
	}

	#[test]
	fn a_place_without_a_pin_shows_its_name_and_no_distance() {
		for (radius_meters, near) in [(150, true), (0, false)] {
			let (ui, _) = screen(ActionDetail {
				radius_meters,
				..action()
			});
			let tree = ui.tree();
			assert!(tree.contains("\"Westminster Bridge\""), "{tree}");
			let line = Finder::text("Be within 150 m of the pin");
			assert_eq!(ui.find_all(&line).len(), usize::from(near));
			for word in ["Be within", "Map of"] {
				assert_eq!(tree.contains(word), near, "{word} in {tree}");
			}
		}
	}

	#[test]
	fn only_the_creator_gets_the_link() {
		crate::partner_test::serve_from("https://app.example.com");
		for (viewer_is_creator, links) in [(true, 1), (false, 0)] {
			let (ui, _) = screen(ActionDetail {
				viewer_is_creator,
				..action()
			});
			assert_eq!(copy_links(&ui), links, "{viewer_is_creator}");
		}
	}

	#[test]
	fn a_link_is_there_while_other_people_can_open_the_page() {
		crate::partner_test::serve_from("https://app.example.com");
		for (state, links) in [
			(ActionAvailability::Draft, 0),
			(ActionAvailability::Held, 0),
			(ActionAvailability::NotYetOpen, 1),
			(ActionAvailability::Open, 1),
			(ActionAvailability::Paused, 1),
			(ActionAvailability::AppUnavailable, 1),
			(ActionAvailability::Closed, 1),
			(ActionAvailability::Full, 1),
			(ActionAvailability::Completed, 1),
		] {
			let (mut ui, _) = screen(creators(state, None));
			// The panel can say more than a small phone shows at once.
			ui.resize(320.0, 1400.0).unwrap();
			ui.pump();
			assert_eq!(copy_links(&ui), links, "{state:?}");
		}
	}

	#[test]
	fn a_build_that_knows_no_address_offers_no_link() {
		for (origin, links) in [(None, 0), (Some("https://app.example.com"), 1)] {
			if let Some(origin) = origin {
				crate::partner_test::serve_from(origin);
			}
			let (ui, _) = screen(creators(ActionAvailability::Open, None));
			ui.find(&Finder::text("This is your action")).unwrap();
			assert_eq!(copy_links(&ui), links, "{origin:?}");
		}
	}

	const NOBODY: &str = "Nobody else has started this yet. When someone does, you'll see it here.";

	/// The creator's page, saying `uptake` about an action in `state`.
	fn creators(state: ActionAvailability, uptake: Option<ActionUptake>) -> ActionDetail {
		ActionDetail {
			viewer_is_creator: true,
			availability: Some(state),
			uptake,
			..action()
		}
	}

	#[test]
	fn a_creator_reads_how_people_take_it_up_one_line_at_a_time() {
		let taken = |taken, total| Some(PayoutsTaken { taken, total });
		for (uptake, lines) in [
			(ActionUptake::default(), &[NOBODY][..]),
			(
				ActionUptake {
					people_started: 1,
					payouts: taken(0, 1),
					..ActionUptake::default()
				},
				&[
					"1 person started",
					"No verified completions yet",
					"0 of 1 reward taken",
				],
			),
			(
				ActionUptake {
					people_started: 5,
					being_checked: 1,
					verified: 1,
					not_accepted: 1,
					payouts: None,
				},
				&[
					"5 people started",
					"1 attempt being checked",
					"1 verified completion",
					"1 attempt not accepted",
				],
			),
			(
				ActionUptake {
					people_started: 5,
					being_checked: 2,
					verified: 12,
					not_accepted: 3,
					payouts: taken(4, 10),
				},
				&[
					"5 people started",
					"2 attempts being checked",
					"12 verified completions",
					"3 attempts not accepted",
					"4 of 10 rewards taken",
				],
			),
			// The creator can win one of their own rewards.
			(
				ActionUptake {
					payouts: taken(1, 10),
					..ActionUptake::default()
				},
				&[NOBODY, "1 of 10 rewards taken"],
			),
		] {
			let (mut ui, _) = screen(creators(ActionAvailability::Open, Some(uptake)));
			for width in [320.0, 390.0, 1200.0] {
				ui.resize(width, 1400.0).unwrap();
				ui.pump();
				let list = ui.find(&Finder::test_id("action-uptake")).unwrap().frame;
				let places: Vec<_> = lines
					.iter()
					.map(|line| ui.find(&Finder::text(*line)).unwrap().frame)
					.collect();
				assert!(
					places.is_sorted_by(|a, b| (a.y, a.x) < (b.y, b.x)),
					"{places:?}"
				);
				for place in places {
					assert!(place.x >= list.x && place.x + place.width <= width - 16.0);
					assert!(place.y >= list.y && place.y + place.height <= list.y + list.height);
				}
			}
			assert_eq!(
				ui.find_all(&Finder::test_id("action-uptake-line")).len(),
				lines.len(),
				"nothing else is said: {}",
				ui.tree()
			);
		}
	}

	#[test]
	fn an_action_nobody_can_start_promises_no_news() {
		for (state, words) in [
			(ActionAvailability::NotYetOpen, NOBODY),
			(ActionAvailability::Paused, NOBODY),
			(ActionAvailability::Closed, "Nobody else has started this."),
			(ActionAvailability::Full, "Nobody else has started this."),
			(
				ActionAvailability::Completed,
				"Nobody else has started this.",
			),
			(
				ActionAvailability::AppUnavailable,
				"Nobody else has started this.",
			),
		] {
			let (mut ui, _) = screen(creators(state, Some(ActionUptake::default())));
			// What to do about an App comes first and can fill a small screen.
			ui.resize(390.0, 2000.0).unwrap();
			ui.find(&Finder::text(words)).unwrap();
		}
	}

	#[test]
	fn rewards_taken_stay_on_the_page_after_the_reward_ends() {
		let (ui, _) = screen(ActionDetail {
			rewarded: false,
			funded: false,
			reward_label: String::new(),
			payouts_remaining: None,
			..creators(
				ActionAvailability::Open,
				Some(ActionUptake {
					people_started: 4,
					verified: 4,
					payouts: Some(PayoutsTaken {
						taken: 3,
						total: 10,
					}),
					..ActionUptake::default()
				}),
			)
		});
		ui.find(&Finder::text("3 of 10 rewards taken")).unwrap();
		assert!(!ui.tree().contains("in escrow"));
	}

	#[test]
	fn only_the_creator_of_a_published_action_sees_uptake() {
		let counts = Some(ActionUptake {
			people_started: 5,
			..ActionUptake::default()
		});
		let mut leaked = creators(ActionAvailability::Open, counts);
		leaked.viewer_is_creator = false;
		for item in [
			action(),
			leaked,
			creators(ActionAvailability::Draft, None),
			// An older server doesn't say.
			creators(ActionAvailability::Open, None),
		] {
			let (ui, _) = screen(item);
			assert!(ui.find_all(&Finder::test_id("action-uptake")).is_empty());
			assert!(!ui.tree().contains("people started"));
		}
	}

	/// The server's answer about the creator's own escrow.
	fn escrow_at(stage: RewardEscrowStage) {
		let amount = |label: &str| RewardAmount {
			atoms: 1,
			label: label.into(),
		};
		use_query_client().set_query_data(
			&query_scope::<GetRewardEscrow>(),
			GetRewardEscrow {
				action_id: "river".into(),
			}
			.into(),
			RewardEscrowView {
				stage,
				in_escrow: amount("40 USDC"),
				owed: amount("4 USDC"),
				returning: amount("36 USDC"),
				returnable_from_unix: Some(32_472_349_200),
				creator_wallet: Some("7xKXtg2CW87d97TXJSDpbD5jBkheTqA83TZRuJosgAsU".into()),
				mismatch: None,
			},
		);
	}

	#[test]
	fn a_creator_still_reaches_their_reward_after_it_ends() {
		// Neither the action nor its uptake mentions a reward any more.
		let ended = ActionDetail {
			rewarded: false,
			funded: false,
			reward_label: String::new(),
			payouts_remaining: None,
			..creators(ActionAvailability::Open, None)
		};
		for (item, stage, words) in [
			(
				creators(ActionAvailability::Open, None),
				RewardEscrowStage::Running,
				"This reward is still running.",
			),
			(
				ended,
				RewardEscrowStage::Ended,
				"This reward has ended, so new proof doesn't earn it.",
			),
		] {
			let (mut ui, _) = screen_with(item, || escrow_at(stage));
			ui.resize(390.0, 1400.0).unwrap();
			ui.pump();
			let panel = ui.find(&Finder::text("This is your action")).unwrap().frame;
			let words = ui.find(&Finder::text(words)).unwrap().frame;
			let amount = ui.find(&Finder::text("40 USDC · in escrow")).unwrap().frame;
			assert!(panel.y < words.y && words.y < amount.y);
		}
	}

	#[test]
	fn a_participant_never_sees_the_creators_reward() {
		// Even if an answer meant for the creator were still in the cache.
		let (ui, _) = screen_with(action(), || escrow_at(RewardEscrowStage::Running));
		assert!(ui.find_all(&Finder::test_id("escrow")).is_empty());
		for words in [
			"Your reward",
			"40 USDC",
			"owed to people",
			"End this reward",
		] {
			assert!(!ui.tree().contains(words), "{words}");
		}
	}

	#[test]
	fn a_refused_start_is_explained_and_can_be_tried_again() {
		for (code, words) in [
			(
				"actionUnavailable",
				"This action can't be started right now.",
			),
			(
				"appProofUnavailable",
				"This action can't be started right now.",
			),
			("notFound", "This action isn't here"),
			(
				"somethingNew",
				"Something went wrong. Try again in a moment.",
			),
		] {
			let calls = Arc::new(AtomicUsize::new(0));
			let counted = calls.clone();
			let scope = MutationScope::new(move |_: BeginAttempt| {
				counted.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<AttemptOpened, _>(FnError::Server(code.into())))
			});
			let navigation = Navigation::new(Action {
				action: "river".into(),
			});
			let (mut ui, client) = visit(&navigation, scope, || answer(action()));
			for attempt in 1..=2 {
				ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
					.unwrap();
				crate::test_runtime::settle();
				ui.pump();
				assert_eq!(calls.load(Ordering::SeqCst), attempt, "{code}");
				let reason = ui.find(&Finder::test_id("action-start-reason")).unwrap();
				let text = ui.find(&Finder::text(words)).unwrap();
				assert!(reason.frame.y <= text.frame.y);
				assert!(!ui.tree().contains(code));
				assert!(enabled(&ui), "{code}");
			}
			// Only a refusal about the action itself has something new to load.
			let changed = code != "somethingNew";
			let read = GetAction {
				action_id: "river".into(),
			};
			let page = client
				.get_query_state(&query_scope::<GetAction>(), &read.into())
				.unwrap();
			assert_eq!(page.meta.is_invalidated, changed, "{code}");
		}
	}

	type Answer = Result<ActionDetail, FnError>;

	/// A server that gives this answer to everyone who asks for the action.
	fn server(answer: Answer) -> QueryScope<Args<GetAction>, ActionDetail, FnError> {
		QueryScope::new(move |_: Args<GetAction>| std::future::ready(answer.clone()))
			.with_name(query_scope::<GetAction>().name())
	}

	fn gone() -> FnError {
		FnError::Server("notFound".into())
	}

	/// The page after a press of Start that is refused. It shows the action as
	/// it was, and the server gives `now` to whoever asks again.
	fn refused(refusal: FnError, now: Answer) -> WidgetTester {
		crate::test_runtime::set_clock(time(OPENS).timestamp_millis());
		let begin = MutationScope::new(move |_: BeginAttempt| {
			std::future::ready(Err::<AttemptOpened, _>(refusal.clone()))
		});
		let navigation = Navigation::new(Action {
			action: "river".into(),
		});
		let (mut ui, _) = visit(&navigation, begin, || answer_from(&server(now), action()));
		ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap();
		crate::test_runtime::settle();
		ui.pump();
		ui
	}

	/// The page of someone who comes to an action that isn't there.
	fn fresh_visit_to_nothing() -> WidgetTester {
		let navigation = Navigation::new(Action {
			action: "river".into(),
		});
		let (mut ui, _) = visit(&navigation, mutation_scope::<BeginAttempt>(), || {
			let client = use_query_client();
			Executor::spawn_local(async move {
				let read = GetAction {
					action_id: "river".into(),
				};
				client
					.prefetch_query(&server(Err(gone())), read.into())
					.await;
			});
			// So that the page finds this server, not the real one.
			crate::test_runtime::settle();
		});
		crate::test_runtime::settle();
		ui.pump();
		ui
	}

	const OUT_OF_DATE: [&str; 3] = ["actionUnavailable", "appProofUnavailable", "notFound"];

	#[test]
	fn a_refused_start_shows_what_became_of_the_action() {
		for code in OUT_OF_DATE {
			for (availability, words) in [
				(
					ActionAvailability::Paused,
					"It's paused, so nobody can start it.",
				),
				(
					ActionAvailability::AppUnavailable,
					"This action can't be started right now.",
				),
			] {
				let now = ActionDetail {
					availability: Some(availability),
					..action()
				};
				let ui = refused(FnError::Server(code.into()), Ok(now));
				assert!(!enabled(&ui), "{code}");
				assert!(status(&ui).contains(words), "{}", status(&ui));
			}
		}
	}

	/// A server that has no such action until it was asked this often, and how
	/// often it was asked.
	fn missing(
		until: usize,
	) -> (
		QueryScope<Args<GetAction>, ActionDetail, FnError>,
		Arc<AtomicUsize>,
	) {
		crate::test_runtime::set_clock(time(OPENS).timestamp_millis());
		let asked = Arc::new(AtomicUsize::new(0));
		let count = asked.clone();
		let server = QueryScope::new(move |_: Args<GetAction>| {
			let is_there = count.fetch_add(1, Ordering::SeqCst) >= until;
			std::future::ready(if is_there { Ok(action()) } else { Err(gone()) })
		})
		.with_name(query_scope::<GetAction>().name());
		(server, asked)
	}

	/// Opens the page after `before`, does `then` there, and lets 25 seconds
	/// pass. An answer stays fresh for thirty.
	fn left_open(before: impl FnOnce(), then: impl FnOnce(&mut WidgetTester)) -> WidgetTester {
		let begin = MutationScope::new(|_: BeginAttempt| {
			std::future::ready(Err::<AttemptOpened, _>(gone()))
		});
		let navigation = Navigation::new(Action {
			action: "river".into(),
		});
		let (mut ui, _) = visit(&navigation, begin, before);
		then(&mut ui);
		for _ in 0..5 {
			crate::test_runtime::advance(Duration::from_secs(5));
			ui.pump();
		}
		ui
	}

	/// One read. The query itself tries three times more.
	const TRIES: usize = 4;

	#[test]
	fn a_withdrawn_action_is_not_asked_for_again_with_every_redraw() {
		let (server, asked) = missing(usize::MAX);
		let start = |ui: &mut WidgetTester| {
			ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
				.unwrap();
		};
		let ui = left_open(|| answer_from(&server, action()), start);
		assert!(ui.find(&Finder::text("This action isn't here")).is_ok());
		assert_eq!(asked.load(Ordering::SeqCst), TRIES);
	}

	#[test]
	fn a_link_that_led_nowhere_is_asked_about_once_on_the_next_visit() {
		for (until, title, asks) in [
			(TRIES, action().title.as_str(), 1),
			(usize::MAX, "This action isn't here", TRIES),
		] {
			let (server, asked) = missing(until);
			let before = || {
				let earlier = Owner::new();
				earlier.with(|| {
					let read = Args::new(GetAction {
						action_id: "river".into(),
					});
					use_query(server.clone(), move || read.clone());
				});
				crate::test_runtime::advance(Duration::from_secs(10));
				earlier.cleanup();
				assert_eq!(asked.load(Ordering::SeqCst), TRIES);
				// They saved an action of their own since, which calls every action
				// out of date.
				drop(use_query_client().invalidate_scope(&server));
			};
			let ui = left_open(before, |_| {});
			assert!(ui.find(&Finder::text(title)).is_ok(), "{}", ui.tree());
			assert_eq!(asked.load(Ordering::SeqCst) - TRIES, asks, "{title}");
		}
	}

	#[test]
	fn a_refusal_is_over_once_the_action_can_be_started_again() {
		let paused = ActionDetail {
			availability: Some(ActionAvailability::Paused),
			..action()
		};
		let server = server(Ok(paused));
		let begin = MutationScope::new(|_: BeginAttempt| {
			std::future::ready(Err(FnError::Server("actionUnavailable".into())))
		});
		let navigation = Navigation::new(Action {
			action: "river".into(),
		});
		let (mut ui, client) = visit(&navigation, begin, || answer_from(&server, action()));
		ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap();
		crate::test_runtime::settle();
		ui.pump();
		assert_eq!(status(&ui), "It's paused, so nobody can start it.");
		let action_id = "river".into();
		client.set_query_data(&server, GetAction { action_id }.into(), action());
		ui.pump();
		assert!(enabled(&ui));
		assert!(!ui.tree().contains("can't be started"), "{}", ui.tree());
	}

	#[test]
	fn a_refused_start_on_a_withdrawn_action_leaves_nothing_of_it() {
		let fresh = fresh_visit_to_nothing();
		fresh.find(&Finder::text("This action isn't here")).unwrap();
		for words in ["Opening", "We couldn't open this action", "Start"] {
			assert!(!fresh.tree().contains(words), "{}", fresh.tree());
		}
		for code in OUT_OF_DATE {
			let ui = refused(FnError::Server(code.into()), Err(gone()));
			assert_eq!(ui.tree(), fresh.tree(), "{code}");
		}
	}

	#[test]
	fn a_withdrawn_action_stays_away_while_the_page_asks_again() {
		let mut ui = refused(gone(), Err(gone()));
		for _ in 0..20 {
			crate::test_runtime::advance(Duration::from_secs(1));
			ui.pump();
			ui.find(&Finder::text("This action isn't here")).unwrap();
			assert!(!ui.tree().contains(&action().title));
		}
	}

	#[test]
	fn a_start_that_fails_for_another_reason_keeps_the_page() {
		let offline = || FnError::Network("offline".into());
		for (refusal, now) in [
			// It says nothing about the action, so nobody asks again.
			(offline(), Err(gone())),
			(FnError::Server("accountClosed".into()), Err(gone())),
			(FnError::Server("something went wrong".into()), Err(gone())),
			// Asking again fails.
			(FnError::Server("actionUnavailable".into()), Err(offline())),
			(gone(), Err(FnError::Server("something went wrong".into()))),
		] {
			let mut ui = refused(refusal.clone(), now);
			for _ in 0..20 {
				ui.find(&Finder::text(action().title)).unwrap();
				assert!(enabled(&ui), "{refusal:?}");
				crate::test_runtime::advance(Duration::from_secs(1));
				ui.pump();
			}
		}
	}

	const OPENS: &str = "2026-12-24T09:00:00+00:00";
	const CLOSES: &str = "2026-12-24T09:30:00+00:00";

	fn time(at: &str) -> Timestamp {
		at.parse().unwrap()
	}

	/// The page of an action with dates, and the server that keeps to them.
	struct Dated {
		ui: WidgetTester,
		navigation: Navigation,
		/// When the page asked, in seconds after the action opens on the phone.
		asked: Arc<Mutex<Vec<i64>>>,
		down: Arc<AtomicBool>,
		withdrawn: Arc<AtomicBool>,
		/// How many seconds the phone's clock is ahead of the server's.
		fast: Arc<AtomicU64>,
	}

	impl Dated {
		/// Opens the page when the phone, `fast` seconds ahead, shows `at`.
		fn open(at: &str, fast: u64) -> Self {
			Self::serving(at, fast, |now| ActionDetail {
				availability: Some(if now >= time(CLOSES) {
					ActionAvailability::Closed
				} else if now >= time(OPENS) {
					ActionAvailability::Open
				} else {
					ActionAvailability::NotYetOpen
				}),
				opens_at: Some(OPENS.into()),
				closes_at: Some(CLOSES.into()),
				..action()
			})
		}

		/// The same for a server that says what `answer` does at its own time.
		fn serving(at: &str, fast: u64, answer: fn(Timestamp) -> ActionDetail) -> Self {
			crate::test_runtime::set_clock(time(at).timestamp_millis());
			let asked = Arc::new(Mutex::new(Vec::new()));
			let down = Arc::new(AtomicBool::new(false));
			let withdrawn = Arc::new(AtomicBool::new(false));
			let fast = Arc::new(AtomicU64::new(fast));
			let ahead = fast.clone();
			let current = move || {
				let ahead = Duration::from_secs(ahead.load(Ordering::SeqCst));
				answer(availability::now() - ahead)
			};
			let first = current();
			let (requests, broken) = (asked.clone(), down.clone());
			let away = withdrawn.clone();
			let server = QueryScope::new(move |_: Args<GetAction>| {
				let after = availability::now() - time(OPENS);
				requests.lock().unwrap().push(after.num_seconds());
				std::future::ready(if broken.load(Ordering::SeqCst) {
					Err(FnError::Server("unavailable".into()))
				} else if away.load(Ordering::SeqCst) {
					Err(gone())
				} else {
					Ok(current())
				})
			})
			.with_name(query_scope::<GetAction>().name());
			let navigation = Navigation::new(crate::Route::Do);
			navigation.navigate(Action {
				action: "river".into(),
			});
			let (ui, _) = visit(&navigation, mutation_scope::<BeginAttempt>(), || {
				answer_from(&server, first);
			});
			Self {
				ui,
				navigation,
				asked,
				down,
				withdrawn,
				fast,
			}
		}

		/// Lets time pass and shows what came of it. Nobody touches the page.
		fn pass(&mut self, seconds: u64) {
			crate::test_runtime::advance(Duration::from_secs(seconds));
			self.ui.pump();
		}

		fn asked(&self) -> Vec<i64> {
			self.asked.lock().unwrap().clone()
		}

		/// Whether Start is on, and what the line above it says.
		fn start(&self) -> (bool, String) {
			(enabled(&self.ui), status(&self.ui))
		}
	}

	fn said(on: bool, words: &str) -> (bool, String) {
		(on, words.to_owned())
	}

	#[test]
	fn start_follows_the_server_when_the_action_opens_and_closes_on_screen() {
		let mut page = Dated::open("2026-12-24T08:59:40Z", 0);
		let not_yet = said(false, "Opens 24 December, 09:00 UTC");
		assert_eq!(page.start(), not_yet);
		page.pass(19);
		assert_eq!((page.asked(), page.start()), (vec![], not_yet));
		page.pass(1);
		assert_eq!(page.asked(), [0]);
		assert_eq!(page.start(), said(true, "It's open now, so you can start."));
		page.ui
			.find(&Finder::text("Open until 24 December, 09:30 UTC"))
			.unwrap();

		page.pass(30 * 60);
		assert_eq!(page.asked(), [0, 30 * 60]);
		assert_eq!(page.start(), said(false, "Closed 24 December, 09:30 UTC"));
		// It won't open again, so there is nothing left to ask.
		page.pass(24 * 60 * 60);
		assert_eq!(page.asked().len(), 2);
	}

	#[test]
	fn a_fast_phone_asks_less_and_less_often_until_the_server_opens_it() {
		let mut page = Dated::open("2026-12-24T08:59:40Z", 150);
		page.pass(20 + 149);
		assert_eq!(page.asked(), [0, 1, 2, 4, 8, 16, 32, 64, 124]);
		assert_eq!(page.start(), said(false, "Opens 24 December, 09:00 UTC"));
		page.pass(35);
		assert_eq!(page.asked().last(), Some(&184));
		assert!(page.start().0);
	}

	#[test]
	fn a_clock_that_is_corrected_does_not_delay_the_question() {
		let mut page = Dated::open("2026-12-24T08:59:40Z", 150);
		page.pass(20 + 30);
		let early = page.asked().len();
		page.fast.store(0, Ordering::SeqCst);
		crate::test_runtime::set_clock(time("2026-12-24T08:58:00Z").timestamp_millis());
		page.pass(119);
		assert_eq!(page.asked().len(), early);
		page.pass(1);
		assert_eq!(page.asked()[early..], [0]);
		assert!(page.start().0);
	}

	#[test]
	fn a_page_that_was_left_stops_asking_and_catches_up_on_return() {
		let mut page = Dated::open("2026-12-24T08:59:50Z", 0);
		page.navigation.navigate(crate::Route::Do);
		page.ui.pump();
		page.pass(15);
		assert!(page.asked().is_empty());
		// The answer it kept is new enough to show, but the action has opened.
		page.navigation.back();
		page.ui.pump();
		assert!(!page.start().0);
		page.pass(0);
		assert_eq!(page.asked(), [5]);
		assert!(page.start().0);
	}

	#[test]
	fn a_failed_question_leaves_the_page_alone_and_is_asked_again() {
		let mut page = Dated::open("2026-12-24T08:59:50Z", 0);
		page.down.store(true, Ordering::SeqCst);
		page.pass(5 * 60);
		let failed = page.asked().len();
		assert!((2..40).contains(&failed), "{failed}");
		assert_eq!(page.start(), said(false, "Opens 24 December, 09:00 UTC"));
		page.ui.find(&Finder::text(action().title)).unwrap();
		assert!(!page.ui.tree().contains("We couldn't open this action"));
		page.down.store(false, Ordering::SeqCst);
		page.pass(70);
		assert!(page.start().0);
	}

	/// It can be held for safety while someone's proof is being checked, or
	/// before it was due to open or close.
	#[test]
	fn an_action_that_goes_away_is_not_asked_about_without_end() {
		let visits: [fn() -> Dated; 3] = [
			|| Dated::open("2026-12-24T08:59:50Z", 0),
			|| Dated::open("2026-12-24T09:29:50Z", 0),
			|| {
				Dated::serving(OPENS, 0, |_| ActionDetail {
					mine: Some(mine(AttemptStatus::Verifying)),
					..action()
				})
			},
		];
		for visit in visits {
			let mut page = visit();
			page.withdrawn.store(true, Ordering::SeqCst);
			for _ in 0..60 {
				page.pass(5);
			}
			page.ui
				.find(&Finder::text("This action isn't here"))
				.unwrap();
			assert_eq!(page.asked().len(), TRIES, "{:?}", page.asked());
		}
	}

	#[test]
	fn a_phone_that_slept_past_the_opening_time_asks_when_it_wakes() {
		let mut page = Dated::open("2026-12-20T09:00:00Z", 0);
		page.pass(20);
		assert!(page.asked().is_empty());
		crate::test_runtime::set_clock(time("2026-12-24T09:10:00Z").timestamp_millis());
		page.pass(5);
		assert_eq!(page.asked().len(), 1);
		assert!(page.start().0);
	}

	#[test]
	fn proof_that_is_being_checked_shows_its_answer_by_itself() {
		let mut page = Dated::serving(OPENS, 0, |now| {
			let checked = now >= time("2026-12-24T09:00:12Z");
			ActionDetail {
				mine: Some(AttemptRow {
					reason: checked.then_some(ProofReason::OutsideArea),
					..mine(if checked {
						AttemptStatus::Rejected
					} else {
						AttemptStatus::Verifying
					})
				}),
				..action()
			}
		});
		page.ui.find(&Finder::text("Checking your proof")).unwrap();
		page.pass(10);
		assert_eq!(page.asked(), [5, 10]);
		let why = "Your phone put you outside this action's area.";
		assert!(!page.ui.tree().contains(why));
		page.pass(5);
		page.ui.find(&Finder::text(why)).unwrap();
		// That is the last word on it.
		page.pass(60 * 60);
		assert_eq!(page.asked(), [5, 10, 15]);
	}

	#[test]
	fn proof_is_asked_about_again_right_after_the_clock_is_set_back() {
		for failed in [false, true] {
			let mut page = Dated::serving("2026-12-24T10:00:00Z", 60 * 60, |now| ActionDetail {
				mine: Some(mine(if now >= time("2026-12-24T09:01:30Z") {
					AttemptStatus::PendingReview
				} else {
					AttemptStatus::Verifying
				})),
				..action()
			});
			// The last answer or failure is about an hour ahead of what follows.
			page.down.store(failed, Ordering::SeqCst);
			page.pass(60);
			page.down.store(false, Ordering::SeqCst);
			page.fast.store(0, Ordering::SeqCst);
			crate::test_runtime::set_clock(time("2026-12-24T09:01:00Z").timestamp_millis());
			let early = page.asked().len();
			page.pass(40);
			let asked = page.asked().len() - early;
			assert!((6..=8).contains(&asked), "{failed}: {asked}");
			assert!(!page.ui.tree().contains("Checking your proof"));
		}
	}

	#[test]
	fn no_divider_stands_over_nothing_once_an_action_is_finished() {
		for (rewarded, status, dividers) in [
			(false, AttemptStatus::Verified, 0),
			(true, AttemptStatus::Verified, 1),
			(false, AttemptStatus::CollectingEvidence, 1),
		] {
			let mut item = action();
			item.rewarded = rewarded;
			item.mine = Some(mine(status));
			let (ui, _) = screen(item);
			let shown = ui.find_all(&Finder::test_id("action-divider")).len();
			assert_eq!(shown, dividers, "{rewarded} {status:?}");
		}
	}

	#[test]
	fn a_finished_daily_action_says_why_there_is_no_next_time() {
		let paused = "It's paused, so nobody can start it.";
		let full = "Everyone this action could take has already finished it.";
		for (state, recurrence, says) in [
			(
				ActionAvailability::Paused,
				DraftRecurrence::Daily,
				Some(paused),
			),
			(ActionAvailability::Full, DraftRecurrence::Daily, Some(full)),
			// There was never going to be a next time.
			(ActionAvailability::Paused, DraftRecurrence::Once, None),
		] {
			let mut item = action();
			item.availability = Some(state);
			item.recurrence = Some(recurrence);
			item.mine = Some(mine(AttemptStatus::Verified));
			let (ui, _) = screen(item);
			assert!(ui.find_all(&button("Start")).is_empty());
			for words in [paused, full] {
				let shown = !ui.find_all(&Finder::text(words)).is_empty();
				assert_eq!(shown, says == Some(words), "{state:?} {recurrence:?}");
			}
		}
	}

	#[test]
	fn a_daily_action_can_be_started_again_once_the_next_day_begins() {
		const NEXT_DAY: &str = "2026-12-25T00:00:00Z";
		fn day(now: Timestamp, mine: AttemptRow) -> ActionDetail {
			let today = now < time(NEXT_DAY);
			ActionDetail {
				recurrence: Some(DraftRecurrence::Daily),
				closes_at: Some("2026-12-31T00:00:00Z".into()),
				mine: today.then_some(mine),
				again_at: today.then(|| NEXT_DAY.into()),
				..action()
			}
		}
		let days: [fn(Timestamp) -> ActionDetail; 2] = [
			|now| day(now, mine(AttemptStatus::PendingReview)),
			|now| {
				let waiting_for = Some("Trail Log".into());
				let mine = mine(AttemptStatus::CollectingEvidence);
				day(
					now,
					AttemptRow {
						waiting_for,
						..mine
					},
				)
			},
		];
		for day in days {
			let mut page = Dated::serving("2026-12-24T23:59:45Z", 0, day);
			assert_eq!(
				status(&page.ui),
				"You can do it again from 25 December, 00:00 UTC"
			);
			assert!(page.ui.find_all(&button("Start")).is_empty());
			page.pass(15);
			// Once, at midnight.
			assert_eq!(page.asked(), [15 * 60 * 60]);
			assert!(enabled(&page.ui));
			assert!(page.ui.find_all(&Finder::test_id("own-attempt")).is_empty());
		}
	}

	/// The person's own attempt, in `status`.
	fn mine(status: AttemptStatus) -> AttemptRow {
		AttemptRow {
			id: "walk".into(),
			action_id: Some("river".into()),
			action_title: action().title,
			status,
			appeal: AppealStatus::Unavailable,
			appeal_until: None,
			appeal_proof_gone: false,
			appeal_answer: None,
			started_at: Some(OPENS.into()),
			reason: None,
			no_reward: None,
			can_continue: status == AttemptStatus::CollectingEvidence,
			waiting_for: None,
		}
	}

	#[test]
	fn an_unfinished_attempt_ticks_what_is_sent_and_carries_on() {
		let mut item = action();
		item.proofs[0].sent = true;
		item.mine = Some(mine(AttemptStatus::CollectingEvidence));
		let (ui, _) = screen(item);
		ui.find(&Finder::text("Your proof")).unwrap();
		let ticks = ui.find_all(&Finder::aria_role(AriaRole::Img, "Sent"));
		assert_eq!(ticks.len(), 1);
		let first = ui.find(&Finder::text("Photo")).unwrap().frame;
		let tick = ticks[0].frame;
		assert!(tick.x + tick.width <= first.x && tick.y <= first.y + first.height);
		// The step that is left keeps its number.
		assert!(ui.find_all(&Finder::text("1")).is_empty());
		ui.find(&Finder::text("2")).unwrap();
		let carry_on = ui.find(&button("Carry on")).unwrap();
		assert!(carry_on.props.enabled.unwrap_or(true));
		assert!(ui.find_all(&button("Start")).is_empty());
		assert!(ui.find_all(&Finder::test_id("own-attempt")).is_empty());
	}

	#[test]
	fn a_finished_attempt_stands_on_the_page_and_cannot_be_started() {
		for (status, words) in [
			(AttemptStatus::Verifying, "Checking your proof"),
			(AttemptStatus::PendingReview, "With a reviewer"),
			(AttemptStatus::Verified, "Verified"),
			(AttemptStatus::Rejected, "Not accepted"),
			(AttemptStatus::CapacityReached, "This action is full"),
		] {
			let mut item = action();
			for proof in &mut item.proofs {
				proof.sent = true;
			}
			item.mine = Some(mine(status));
			let (mut ui, _) = screen(item);
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			ui.find(&Finder::test_id("own-attempt")).unwrap();
			assert!(ui.tree().contains(words), "{status:?}: {}", ui.tree());
			for label in ["Start", "Carry on"] {
				assert!(ui.find_all(&button(label)).is_empty(), "{status:?}");
			}
			assert!(
				ui.find_all(&Finder::test_id("action-start-reason"))
					.is_empty()
			);
		}
	}

	/// The App can still answer once nobody can send new proof.
	#[test]
	fn an_attempt_that_waits_for_an_app_leads_to_its_answer_and_to_nothing_else() {
		let full = "Everyone this action could take has already finished it.";
		for state in [
			ActionAvailability::Open,
			ActionAvailability::Paused,
			ActionAvailability::Full,
			ActionAvailability::Closed,
		] {
			let mut item = action();
			item.availability = Some(state);
			item.proofs.truncate(1);
			item.proofs[0].kind = ProofKind::App;
			let proof = item.proofs[0].id.clone();
			item.mine = Some(AttemptRow {
				can_continue: state == ActionAvailability::Open,
				waiting_for: Some("Trail Log".into()),
				..mine(AttemptStatus::CollectingEvidence)
			});
			let (mut ui, navigation) = screen(item);
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			ui.find(&Finder::test_id("own-attempt")).unwrap();
			ui.find(&Finder::text("Waiting for Trail Log")).unwrap();
			for label in ["Start", "Carry on"] {
				assert!(ui.find_all(&button(label)).is_empty(), "{state:?}");
			}
			for words in [full, "Not finished", "In progress"] {
				assert!(!ui.tree().contains(words), "{state:?}: {words}");
			}
			ui.tap(&button("Check for an answer")).unwrap();
			ui.pump();
			let page = crate::Route::Capture(Capture {
				attempt: "walk".into(),
				requirement: proof,
			});
			assert_eq!(navigation.current(), page, "{state:?}");
		}
	}

	#[test]
	fn the_answer_of_an_app_shows_by_itself() {
		let mut page = Dated::serving(OPENS, 0, |now| {
			let answered = now >= time("2026-12-24T09:01:30Z");
			ActionDetail {
				mine: Some(if answered {
					mine(AttemptStatus::Verified)
				} else {
					AttemptRow {
						waiting_for: Some("Trail Log".into()),
						..mine(AttemptStatus::CollectingEvidence)
					}
				}),
				..action()
			}
		});
		page.ui
			.find(&Finder::text("Waiting for Trail Log"))
			.unwrap();
		// It can take an App a day, so the page doesn't ask all the time.
		page.pass(120);
		assert_eq!(page.asked(), [60, 120]);
		page.ui.find(&Finder::text("Verified")).unwrap();
		page.pass(60 * 60);
		assert_eq!(page.asked(), [60, 120]);
	}

	#[test]
	fn the_reward_says_how_often_one_person_can_win_it() {
		for (won, most, words) in [
			(0, 1, "One reward per person"),
			(1, 3, "Up to 3 per person"),
			(3, 3, "You've earned the most this action allows"),
		] {
			let mut item = action();
			item.win_limit = Some(WinLimit { won, most });
			let (mut ui, _) = screen(item.clone());
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			ui.find(&Finder::text(words)).unwrap();
			assert_eq!(ui.tree().contains(REWARD_RULE), won < most, "{words}");
			for still_true in ["2 USDC · in escrow", "20 rewards left"] {
				ui.find(&Finder::text(still_true)).unwrap();
			}
			// Nobody can win it any more, so the limit doesn't matter.
			item.payouts_remaining = Some(0);
			let (mut ui, _) = screen(item);
			ui.resize(390.0, 1600.0).unwrap();
			ui.pump();
			assert!(!ui.tree().contains(words), "{words}");
		}
	}

	/// The page no longer says how to get paid, and this win still needs it.
	#[test]
	fn a_last_win_that_waits_for_a_wallet_says_so_on_its_attempt() {
		let mut item = action();
		item.win_limit = Some(WinLimit { won: 1, most: 1 });
		item.mine = Some(mine(AttemptStatus::Verified));
		let payout = PayoutRow {
			id: "payout".into(),
			attempt_id: item.mine.as_ref().map(|mine| mine.id.clone()),
			action_title: item.title.clone(),
			amount_label: "2 USDC".into(),
			status: PayoutStatus::AwaitingWallet,
			link_wallet_by: Some("2026-12-25T12:00:00Z".into()),
		};
		let (mut ui, _) = screen_with(item, || {
			use_query_client().set_query_data(
				&query_scope::<ListMyPayouts>(),
				ListMyPayouts {}.into(),
				vec![payout],
			);
		});
		ui.resize(390.0, 1600.0).unwrap();
		ui.pump();
		assert!(!ui.tree().contains(REWARD_RULE));
		for words in [
			"Add a wallet to receive 2 USDC",
			"Link a wallet by 25 December",
		] {
			assert!(ui.tree().contains(words), "{words}: {}", ui.tree());
		}
		ui.find(&button("Add a wallet")).unwrap();
	}

	/// The page of an open action whose server takes three seconds to start it.
	struct Slow {
		ui: WidgetTester,
		navigation: Navigation,
		sent: Arc<AtomicUsize>,
	}

	impl Slow {
		fn open(reply: Result<&str, &str>) -> Self {
			crate::test_runtime::set_clock(time(OPENS).timestamp_millis());
			let reply = reply
				.map(|attempt| AttemptOpened {
					attempt_id: attempt.into(),
					requirement_id: "photo".into(),
				})
				.map_err(|code| FnError::Server(code.into()));
			let sent = Arc::new(AtomicUsize::new(0));
			let counted = sent.clone();
			let begin = MutationScope::new(move |_: BeginAttempt| {
				counted.fetch_add(1, Ordering::SeqCst);
				let reply = reply.clone();
				async move {
					leptoskit::query::sleep(Duration::from_secs(3)).await;
					reply
				}
			});
			let navigation = Navigation::new(crate::Route::Do);
			navigation.navigate(Action {
				action: "river".into(),
			});
			let (ui, _) = visit(&navigation, begin, || answer(action()));
			Self {
				ui,
				navigation,
				sent,
			}
		}

		/// Presses Start this many times before the page shows the first press.
		fn press(&mut self, times: usize) {
			let frame = start(&self.ui).frame;
			let (x, y) = (frame.x + frame.width / 2.0, frame.y + frame.height / 2.0);
			let surface = self.ui.surface();
			let target = surface.hit_test(x, y).unwrap();
			for _ in 0..times {
				surface.dispatch_event(target, &NativeEvent::Press);
			}
			self.pass(0);
		}

		fn pass(&mut self, seconds: u64) {
			crate::test_runtime::advance(Duration::from_secs(seconds));
			self.ui.pump();
		}

		fn sent(&self) -> usize {
			self.sent.load(Ordering::SeqCst)
		}

		/// Start waits for its answer, and the line above it says so.
		fn assert_starting(&self) {
			assert_eq!(ButtonState::of(&start(&self.ui)), ButtonState::BUSY);
			assert_eq!(status(&self.ui), "Starting…");
		}

		/// Start is on, and one press sends one more request.
		fn assert_start_works(&mut self) {
			assert!(enabled(&self.ui), "Start is still off");
			let before = self.sent();
			self.press(1);
			assert_eq!(self.sent(), before + 1);
			self.assert_starting();
		}

		fn capture() -> crate::Route {
			crate::Route::Capture(Capture {
				attempt: "walk".into(),
				requirement: "photo".into(),
			})
		}
	}

	#[test]
	fn pressing_start_again_while_it_waits_sends_nothing() {
		let mut page = Slow::open(Ok("walk"));
		page.press(2);
		assert_eq!(page.sent(), 1);
		page.press(2);
		page.pass(1);
		page.press(1);
		assert_eq!(page.sent(), 1);
		page.pass(2);
		assert_eq!(page.navigation.current(), Slow::capture());
	}

	#[test]
	fn start_says_that_it_is_starting_until_the_answer_comes() {
		let mut page = Slow::open(Ok("walk"));
		page.press(1);
		page.assert_starting();
		page.pass(2);
		page.assert_starting();
		page.pass(1);
		assert_eq!(page.navigation.current(), Slow::capture());
	}

	#[test]
	fn a_slow_refusal_turns_start_on_again_with_its_reason() {
		let mut page = Slow::open(Err("actionUnavailable"));
		for _ in 0..2 {
			page.assert_start_works();
			page.pass(3);
			assert!(enabled(&page.ui));
			assert_eq!(status(&page.ui), "This action can't be started right now.");
		}
	}

	#[test]
	fn start_works_again_after_coming_back_from_the_capture_page() {
		let mut page = Slow::open(Ok("walk"));
		page.assert_start_works();
		page.pass(3);
		assert_eq!(page.navigation.current(), Slow::capture());
		page.navigation.back();
		page.ui.pump();
		page.assert_start_works();
	}

	#[test]
	fn start_works_again_after_leaving_while_it_waits() {
		for answer in [Ok("walk"), Err("actionUnavailable")] {
			let mut page = Slow::open(answer);
			page.assert_start_works();
			page.navigation.navigate(crate::Route::Do);
			page.ui.pump();
			page.pass(1);
			page.navigation.back();
			page.ui.pump();
			page.assert_start_works();
			page.pass(2);
			if answer.is_err() {
				// That was the refusal of the press before leaving.
				page.assert_starting();
			}
			page.pass(1);
			if answer.is_ok() {
				assert_eq!(page.navigation.current(), Slow::capture());
			} else {
				assert!(enabled(&page.ui));
			}
		}
	}

	#[test]
	fn an_answer_that_comes_after_leaving_changes_nothing() {
		for answer in [Ok("walk"), Err("actionUnavailable")] {
			let mut page = Slow::open(answer);
			page.assert_start_works();
			page.navigation.navigate(crate::Route::Do);
			page.ui.pump();
			page.pass(3);
			assert_eq!(page.navigation.current(), crate::Route::Do);
			page.navigation.back();
			page.ui.pump();
			page.assert_start_works();
		}
	}

	const LIVE_IN_THE_APP: &str = "You take the proof live, in the Verily app on your phone.";

	fn open_app() -> Finder {
		Finder::aria_role(AriaRole::Button, "Open the Verily app")
	}

	/// Whether the page leads to the app, which takes the place of Start.
	fn leads_to_the_app(ui: &WidgetTester) -> bool {
		let leads = ui.find(&open_app()).is_ok();
		assert_eq!(ui.find(&Finder::text(LIVE_IN_THE_APP)).is_ok(), leads);
		let starts = ["Start", "Carry on"].map(|label| ui.find(&button(label)).is_ok());
		assert_eq!(starts.contains(&true), !leads, "{}", ui.tree());
		leads
	}

	/// The page of `item`, and how many attempts it has asked the server for.
	fn counted(item: ActionDetail) -> (WidgetTester, Navigation, Arc<AtomicUsize>) {
		let sent = Arc::new(AtomicUsize::new(0));
		let counted = sent.clone();
		let begin = MutationScope::new(move |_: BeginAttempt| {
			counted.fetch_add(1, Ordering::SeqCst);
			std::future::ready(Ok(AttemptOpened {
				attempt_id: "walk".into(),
				requirement_id: "photo".into(),
			}))
		});
		let navigation = Navigation::new(Action {
			action: item.id.clone(),
		});
		let (ui, _) = visit(&navigation, begin, || answer(item));
		(ui, navigation, sent)
	}

	fn proven_by(kinds: &[ProofKind]) -> ActionDetail {
		let mut item = action();
		let need = item.proofs[0].clone();
		item.proofs = kinds
			.iter()
			.map(|kind| ProofNeed {
				id: format!("{kind:?}"),
				kind: *kind,
				..need.clone()
			})
			.collect();
		item
	}

	#[test]
	fn a_browser_leads_to_the_app_and_makes_no_attempt() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for kind in [
			ProofKind::Photo,
			ProofKind::Video,
			ProofKind::Audio,
			ProofKind::Presence,
			ProofKind::Movement,
			ProofKind::VenueCode,
		] {
			let (mut ui, navigation, sent) = counted(proven_by(&[kind]));
			assert!(leads_to_the_app(&ui), "{kind:?}");
			let way = ui.find(&open_app()).unwrap().frame;
			assert!(way.y + way.height <= 700.0, "{way:?} is off the screen");
			let here = navigation.current();
			ui.tap(&open_app()).unwrap();
			crate::test_runtime::settle();
			ui.pump();
			assert_eq!(sent.load(Ordering::SeqCst), 0, "{kind:?}");
			assert_eq!(navigation.current(), here);
		}
	}

	#[test]
	fn a_browser_still_starts_what_the_creators_app_confirms() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		let (mut ui, navigation, sent) = counted(proven_by(&[ProofKind::App]));
		assert!(!leads_to_the_app(&ui));
		assert!(enabled(&ui));
		ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap();
		crate::test_runtime::settle();
		assert_eq!(sent.load(Ordering::SeqCst), 1);
		assert_eq!(navigation.current(), Slow::capture());
	}

	#[test]
	fn a_browser_leads_an_unfinished_attempt_to_where_it_can_go_on() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		let unfinished = |mut item: ActionDetail| {
			item.mine = Some(mine(AttemptStatus::CollectingEvidence));
			item
		};
		let mut item = unfinished(action());
		item.proofs[0].sent = true;
		let (mut ui, navigation, sent) = counted(item.clone());
		assert!(leads_to_the_app(&ui));
		let here = navigation.current();
		ui.tap(&open_app()).unwrap();
		crate::test_runtime::settle();
		assert_eq!(sent.load(Ordering::SeqCst), 0);
		assert_eq!(navigation.current(), here);

		item.availability = Some(ActionAvailability::Paused);
		let (ui, ..) = counted(item);
		assert!(!leads_to_the_app(&ui));
		assert_eq!(status(&ui), "It's paused, so nobody can start it.");

		let (mut ui, navigation, sent) = counted(unfinished(proven_by(&[ProofKind::App])));
		assert!(!leads_to_the_app(&ui));
		ui.tap(&button("Carry on")).unwrap();
		crate::test_runtime::settle();
		assert_eq!(sent.load(Ordering::SeqCst), 1);
		assert_eq!(navigation.current(), Slow::capture());
	}

	#[test]
	fn a_browser_shows_how_a_finished_attempt_went_and_no_way_to_the_app() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for (status, words) in [
			(AttemptStatus::Verifying, "Checking your proof"),
			(AttemptStatus::PendingReview, "With a reviewer"),
			(AttemptStatus::Verified, "Verified"),
			(AttemptStatus::Rejected, "Not accepted"),
			(AttemptStatus::CapacityReached, "This action is full"),
		] {
			for again in [None, Some("2026-12-25T00:00:00Z")] {
				let mut item = action();
				item.mine = Some(mine(status));
				item.again_at = again.map(str::to_owned);
				let (ui, _) = screen(item);
				ui.find(&Finder::test_id("own-attempt")).unwrap();
				assert!(ui.tree().contains(words), "{status:?}: {}", ui.tree());
				for label in ["Start", "Carry on", "Open the Verily app"] {
					assert!(ui.find_all(&button(label)).is_empty(), "{label}");
				}
				assert!(!ui.tree().contains(LIVE_IN_THE_APP));
				let next = ui.tree().contains("You can do it again from 25 December");
				assert_eq!(next, again.is_some(), "{status:?}");
			}
		}
	}

	#[test]
	fn a_browser_gives_the_reason_and_no_way_to_what_nobody_can_do() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		for (availability, reason) in [
			(
				ActionAvailability::NotYetOpen,
				"This action can't be started right now.",
			),
			(
				ActionAvailability::Closed,
				"This action can't be started right now.",
			),
			(
				ActionAvailability::Full,
				"Everyone this action could take has already finished it.",
			),
			(
				ActionAvailability::Paused,
				"It's paused, so nobody can start it.",
			),
		] {
			let mut item = action();
			item.availability = Some(availability);
			let (ui, ..) = counted(item);
			assert!(!leads_to_the_app(&ui), "{availability:?}");
			assert!(!enabled(&ui));
			assert_eq!(status(&ui), reason);
		}
		let mut own = proven_by(&[ProofKind::App]);
		own.viewer_is_creator = true;
		let (ui, ..) = counted(own);
		assert!(!leads_to_the_app(&ui) && !enabled(&ui));
		assert!(status(&ui).starts_with("Your App can't confirm you"));
	}

	#[test]
	fn a_browser_leads_to_the_app_once_the_action_opens() {
		let _browser = handoff::on_phone(Phone::Android, Device::Browser);
		let mut page = Dated::open("2026-12-24T08:59:40Z", 0);
		assert!(!leads_to_the_app(&page.ui));
		page.pass(20);
		assert!(leads_to_the_app(&page.ui));
		assert_eq!(status(&page.ui), "It's open now, so you can start.");
		page.pass(30 * 60);
		assert!(!leads_to_the_app(&page.ui));
		assert_eq!(page.start(), said(false, "Closed 24 December, 09:30 UTC"));
	}

	#[test]
	fn the_phone_app_starts_every_kind_of_proof_itself() {
		for kind in [ProofKind::Photo, ProofKind::Presence, ProofKind::App] {
			let (mut ui, navigation, sent) = counted(proven_by(&[kind]));
			assert!(!leads_to_the_app(&ui), "{kind:?}");
			ui.tap(&Finder::aria_role(AriaRole::Button, "Start"))
				.unwrap();
			crate::test_runtime::settle();
			assert_eq!(sent.load(Ordering::SeqCst), 1);
			assert_eq!(navigation.current(), Slow::capture());
		}
	}
}
