//! One action, `/actions/:action`: what to do, where, the proof requirements,
//! and the reward already in escrow, then the way to start.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::use_mutation;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::query_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_router::Route;
use verily_ink::sketches;
use verily_shared::Timestamp;

use crate::availability;
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ActionAvailability;
use crate::model::ActionDetail;
use crate::model::AttemptOpened;
use crate::model::ProofKind;
use crate::model::ProofNeed;
use crate::ops::BeginAttempt;
use crate::ops::GetAction;
use crate::routes::Capture;
use crate::routes::EditAction;
use crate::routes::Navigation;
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
	let action_id = route.action.clone();
	let refused = remember_keyed(&action_id, || None::<FnError>);
	let detail = use_rpc_query(move || GetAction {
		action_id: action_id.clone(),
	});
	let edit = navigation.clone();
	let navigation = navigation.clone();
	let journey = crate::routes::r::request::Journey::current();
	let begin = use_mutation(
		scope
			.with_on_success(move |args| {
				let current = navigation.current();
				if matches!(&current, crate::Route::Action(route) if route.action == args.variables.action_id)
				{
					let next = crate::Route::Capture(Capture {
						attempt: args.data.attempt_id,
						requirement: args.data.requirement_id,
					});
					journey.advance(&current, &next);
					navigation.navigate(next);
				}
			})
			.with_on_error(move |args| {
				if args.error.message() == "actionUnavailable" {
					// It changed since this page loaded. Ask again for the reason.
					let read = GetAction {
						action_id: args.variables.action_id,
					};
					drop(
						args.client
							.invalidate_query(&query_scope::<GetAction>(), &read.into()),
					);
				}
				// The page may be gone by now.
				let _ = refused.try_set(Some(args.error));
			}),
	);
	View()
		.class(format!("{} {}", theme::PANE, theme::TYPE))
		.role(AriaRole::Main)
		.child(
			View()
				.class(theme::COLUMN)
				.child(Show(
					move || detail.is_loading(),
					move || chrome::Loading(l10n.action_loading()).class("pt-6"),
				))
				.child(Show(
					move || detail.is_error(),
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
				.child(Show(
					move || detail.data().is_none() && !detail.is_loading() && !detail.is_error(),
					move || chrome::Heading(l10n.action_not_found_title(), None).class("pt-6"),
				)),
		)
		.child(
			For(
				move || detail.data().into_iter().collect::<Vec<_>>(),
				|item: &ActionDetail| item.id.clone(),
				move |item| {
					let now = availability::now();
					let id = item.id.clone();
					let blocked = availability::blocked(&item, now, &l10n);
					let start = chrome::Primary::builder()
						.label(l10n.action_start())
						.disabled(begin.is_pending() || blocked.is_some())
						.on_press(move || {
							refused.set(None);
							begin.mutate(BeginAttempt {
								action_id: id.clone(),
							});
						})
						.seed(chrome::seed_for(&item.id) + 17)
						.build();
					let reason =
						blocked.or_else(|| refused.get().map(|error| refusal(&error, &l10n)));
					details(item, now, &edit, Start(reason, start))
				},
			)
			.class(theme::PANE),
		)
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

fn details(item: ActionDetail, now: Timestamp, navigation: &Navigation, start: Element) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
	let creator_panel = item.viewer_is_creator.then(|| {
		CreatorPanel(
			item.id.clone(),
			availability::state(&item),
			navigation.clone(),
			seed + 19,
		)
	});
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
			.with(chrome::Title(l10n.action_proof_heading()))
			.with(
				View()
					.role(AriaRole::List)
					.class("gap-1 max-[360px]:flex-row max-[360px]:flex-wrap")
					.children(proofs),
			)
			.with(live.then(|| chrome::Muted(l10n.action_proof_intro()))),
	)
	.class("max-sm:p-3 max-[360px]:py-2 max-sm:gap-1");

	// On phones only the details scroll. On larger screens the footer flows
	// with the rest of the notebook, all in one scrolling column.
	View()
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
						.children(creator_panel)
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
						),
				),
		)
		.child(
			View()
				.test_id("action-footer")
				.class(format!(
					"{} shrink-0 gap-2 pb-4 sm:gap-3 sm:pt-3 sm:pb-16",
					theme::COLUMN
				))
				.child(View().aria_hidden(true).class(format!(
					"sm:hidden h-px shrink-0 opacity-40 {}",
					verily_ink::tone_class("bg", verily_ink::MUTED_INK)
				)))
				.children(item.rewarded.then(|| {
					Reward(
						item.reward_label,
						item.funded,
						item.payouts_remaining,
						seed + 13,
					)
				}))
				.child(start),
		)
}

/// Start, with the reason it is off or was refused right above it.
#[component]
fn Start(reason: Option<String>, button: Element) -> Element {
	View()
		.class("w-full gap-2")
		.children(reason.map(|reason| {
			View()
				.test_id("action-start-reason")
				.role(AriaRole::Status)
				.child(chrome::Body(reason))
		}))
		.child(button)
}

/// Tells the creator what they are looking at, with the way to change it.
#[component]
fn CreatorPanel(
	id: String,
	state: ActionAvailability,
	navigation: Navigation,
	seed: i64,
) -> Element {
	let l10n = use_l10n();
	// Beside Start is the reason for every other state.
	let status = match state {
		ActionAvailability::Draft => Some(l10n.action_creator_draft()),
		ActionAvailability::Open => Some(l10n.action_creator_live()),
		_ => None,
	};
	chrome::Card(
		seed,
		Fragment::new().with(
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
						.label(l10n.action_creator_edit())
						.on_press(move || navigation.navigate(EditAction { action: id.clone() }))
						.seed(seed + 1)
						.build(),
				),
		),
	)
	.class("max-sm:p-3")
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
	let kind = match proof.kind {
		ProofKind::Photo => l10n.do_proof_photo(),
		ProofKind::Video => l10n.do_proof_video(),
		ProofKind::Audio => l10n.do_proof_audio(),
		ProofKind::Note => l10n.review_kind_note(),
		ProofKind::Presence => l10n.do_proof_place(),
		ProofKind::Movement => l10n.do_proof_motion(),
		ProofKind::VenueCode => l10n.do_proof_venue_code(),
		ProofKind::App => l10n.do_proof_app(),
	};
	let title = proof.title.trim();
	let custom = !title.is_empty() && !title.eq_ignore_ascii_case(kind);
	let instructions: Vec<_> = proof
		.instructions
		.as_deref()
		.unwrap_or_default()
		.lines()
		.map(str::trim)
		.filter(|line| !line.is_empty() && !line.eq_ignore_ascii_case(title))
		.map(chrome::Muted)
		.collect();
	View()
		.role(AriaRole::ListItem)
		.class("flex-row gap-2 min-h-8 sm:min-h-11")
		.class(if instructions.is_empty() {
			"items-center"
		} else {
			"items-start pb-2"
		})
		// Short steps can share a line. Creator instructions keep the full measure.
		.class(if custom || !instructions.is_empty() {
			"max-[360px]:w-full"
		} else {
			"max-[360px]:grow max-[360px]:basis-28"
		})
		.child(
			View()
				.class(format!(
					"shrink-0 min-w-7 min-h-7 rounded-full items-center justify-center {}",
					theme::SOFT
				))
				.child(Text(number.to_string()).class(format!(
					"{} {}",
					theme::NUMERAL,
					theme::ink()
				))),
		)
		.child(
			View()
				.class("flex-1 min-w-0")
				.child(chrome::Body(if custom { title } else { kind }))
				.children(custom.then(|| chrome::Label(kind)))
				.children(instructions),
		)
}

/// Only show an amount in escrow when the action has a funded reward.
#[component]
fn Reward(label: String, funded: bool, remaining: Option<i64>, seed: i64) -> Element {
	let l10n = use_l10n();
	if !funded || label.trim().is_empty() {
		return chrome::Card(
			seed,
			Fragment::new()
				.with(chrome::Label(l10n.editor_reward_heading()))
				.with(chrome::Body(l10n.hub_reward_needs_funding())),
		);
	}
	let availability = match remaining {
		Some(count) if count >= 0 => l10n.reward_remaining(count),
		_ => l10n.action_reward_count_unknown().to_owned(),
	};
	let exhausted = remaining == Some(0);
	let amount = if exhausted {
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
							.child(chrome::Label(availability)),
					),
			)
			.with((!exhausted).then(|| chrome::Label(l10n.action_funded_proof_check()))),
	)
	.class("gap-1 max-sm:px-3 max-sm:py-2")
}

#[cfg(test)]
mod tests {
	use super::*;
	use leptoskit::native::NativeKind;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit::remember::ScreenState;
	use leptoskit_testing::{Finder, WidgetTester};
	use std::sync::Arc;
	use std::sync::atomic::{AtomicUsize, Ordering};

	use crate::model::DraftRecurrence;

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
				},
				ProofNeed {
					id: "place".into(),
					kind: ProofKind::Presence,
					title: " Be there ".into(),
					live: true,
					instructions: None,
				},
			],
			rewarded: true,
			funded: true,
			reward_label: "2 USDC".into(),
			paused: false,
			payouts_remaining: Some(20),
			viewer_is_creator: false,
			availability: Some(ActionAvailability::Open),
			opens_at: None,
			closes_at: None,
			recurrence: Some(DraftRecurrence::Once),
		}
	}

	// Use the actual route so Back and the notebook insets consume their normal space.
	fn screen(item: ActionDetail) -> (WidgetTester, Navigation) {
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
			let note = ui
				.find(&Finder::text(
					"Spots go to approved proofs. See Me for wallet setup.",
				))
				.unwrap()
				.frame;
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
			assert_eq!(
				tree.contains("Spots go to approved proofs. See Me for wallet setup."),
				!exhausted
			);
			assert_eq!(tree.contains("in escrow"), !exhausted);
			assert!(tree.contains("2 USDC"));
		}
	}

	#[test]
	fn only_a_funded_amount_gets_escrow_and_wallet_copy() {
		for (rewarded, funded, label) in [
			(false, false, "2 USDC"),
			(true, false, "2 USDC"),
			(true, true, " "),
		] {
			let (ui, _) = screen(ActionDetail {
				rewarded,
				funded,
				reward_label: label.into(),
				..action()
			});
			let tree = ui.tree();
			assert!(
				!tree.contains("in escrow")
					&& !tree.contains("Spots go to approved proofs. See Me for wallet setup.")
			);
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
		use_query_client().set_query_data(
			&query_scope::<GetAction>(),
			GetAction {
				action_id: item.id.clone(),
			}
			.into(),
			item,
		);
	}

	fn start(ui: &WidgetTester) -> leptoskit_testing::Widget {
		ui.find(&Finder::aria_role(AriaRole::Button, "Start"))
			.unwrap()
	}

	fn enabled(ui: &WidgetTester) -> bool {
		start(ui).props.enabled.unwrap_or(true)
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
		item.closes_at = Some("2999-01-03T18:30:00+00:00".into());
		item.recurrence = Some(DraftRecurrence::Daily);
		for availability in [ActionAvailability::Open, ActionAvailability::Full] {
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
			assert!(!enabled(&ui), "{availability:?}");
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
	fn the_creator_sees_whose_it_is_and_can_edit_it() {
		for (availability, status) in [
			(
				ActionAvailability::Draft,
				"It's a draft, so nobody can see it yet.",
			),
			(
				ActionAvailability::Open,
				"It's live. This is what people see.",
			),
		] {
			let (mut ui, navigation) = screen(ActionDetail {
				viewer_is_creator: true,
				availability: Some(availability),
				..action()
			});
			ui.find(&Finder::text("This is your action")).unwrap();
			ui.find(&Finder::text(status)).unwrap();
			// The server lets a creator try their own live action.
			assert_eq!(enabled(&ui), availability == ActionAvailability::Open);
			ui.tap(&Finder::aria_role(AriaRole::Button, "Edit"))
				.unwrap();
			assert_eq!(
				navigation.current(),
				crate::Route::EditAction(EditAction {
					action: "river".into()
				})
			);
		}
		let (ui, _) = screen(action());
		assert!(!ui.tree().contains("This is your action"));
		assert!(
			ui.find_all(&Finder::aria_role(AriaRole::Button, "Edit"))
				.is_empty()
		);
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
			crate::test_runtime::install();
			let calls = Arc::new(AtomicUsize::new(0));
			let counted = calls.clone();
			let scope = MutationScope::new(move |_: BeginAttempt| {
				counted.fetch_add(1, Ordering::SeqCst);
				std::future::ready(Err::<AttemptOpened, _>(FnError::Server(code.into())))
			});
			let route = Action {
				action: "river".into(),
			};
			let navigation = Navigation::new(route.clone());
			let owner = Owner::new();
			let shared = crate::Shared::new();
			let (state, client) = owner.with(|| {
				shared.provide();
				answer(action());
				(ScreenState::new(), use_query_client())
			});
			let mut ui = WidgetTester::new(
				move || {
					owner.cleanup();
					owner.with(|| {
						shared.provide();
						state.provide();
						state.build(|| page(&route, &navigation, scope.clone()))
					})
				},
				320.0,
				700.0,
			)
			.unwrap();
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
			// Only an action that can't be started has a new reason to load.
			let read = GetAction {
				action_id: "river".into(),
			};
			let page = client
				.get_query_state(&query_scope::<GetAction>(), &read.into())
				.unwrap();
			assert_eq!(page.meta.is_invalidated, code == "actionUnavailable");
		}
	}
}
