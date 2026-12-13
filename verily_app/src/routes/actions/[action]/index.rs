//! One action, `/actions/:action`: what to do, where, the proof requirements,
//! and the reward already in escrow, then the way to start.

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_router::Route;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ActionDetail;
use crate::model::ProofKind;
use crate::model::ProofNeed;
use crate::ops::BeginAttempt;
use crate::ops::GetAction;
use crate::routes::Capture;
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
	let l10n = use_l10n();
	let action_id = route.action.clone();
	let detail = use_rpc_query(move || GetAction {
		action_id: action_id.clone(),
	});
	let navigation = navigation.clone();
	let journey = crate::routes::r::request::Journey::current();
	let begin = use_mutation(
		mutation_scope::<BeginAttempt>().with_on_success(move |args| {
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
					let id = item.id.clone();
					let start = chrome::Primary::builder()
						.label(l10n.action_start())
						.disabled(begin.is_pending())
						.on_press(move || {
							begin.mutate(BeginAttempt {
								action_id: id.clone(),
							});
						})
						.seed(chrome::seed_for(&item.id) + 17)
						.build();
					details(item, start)
				},
			)
			.class(theme::PANE),
		)
}

fn details(item: ActionDetail, start: Element) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&item.id);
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
						.children(description)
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

/// Before the attempt these are instructions, in capture order.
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
	View()
		.role(AriaRole::ListItem)
		.class("flex-row items-center gap-2 min-h-8 sm:min-h-11")
		// Short steps can share a line. Creator instructions keep the full measure.
		.class(if custom {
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
				.children(custom.then(|| chrome::Muted(kind))),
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
	use leptoskit::rpc::client::query_scope;
	use leptoskit_testing::{Finder, WidgetTester};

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
				},
				ProofNeed {
					id: "place".into(),
					kind: ProofKind::Presence,
					title: " Be there ".into(),
					live: true,
				},
			],
			rewarded: true,
			funded: true,
			reward_label: "2 USDC".into(),
			paused: false,
			payouts_remaining: Some(20),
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
			use_query_client().set_query_data(
				&query_scope::<GetAction>(),
				GetAction {
					action_id: item.id.clone(),
				}
				.into(),
				item,
			);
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
}
