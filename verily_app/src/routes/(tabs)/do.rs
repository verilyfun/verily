//! The catalogue, `/do`: actions to do, each with its place and reward in
//! view before anyone starts.

#[path = "../../do_map.rs"]
mod map;

use std::sync::Arc;

use leptoskit::component;
use leptoskit::native::Live;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Heading;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::reactive::Executor;
use leptoskit::yoga::Dimension;
use leptoskit_skribble::Shape;
use leptoskit_skribble::Sketch;
use verily_ink::sketches;
use verily_ink::tone_class;

use crate::attempt;
use crate::chrome;
use crate::editor::post_action;
use crate::host;
use crate::l10n::use_l10n;
use crate::location::LocationFault;
use crate::model::ActionCard;
use crate::model::ActionFilter;
use crate::model::CardProof;
use crate::model::MapCell;
use crate::ops::ListActionMap;
use crate::ops::ListAvailableActions;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::step;
use crate::theme;
use crate::theme::Role;

/// The catalogue.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let filter = remember("do.filter", ActionFilter::all);
	let map = remember("do.map", || false);
	let point = remember("do.point", || None);
	let area = remember("do.area", || None);
	let nearby = filter.get() == ActionFilter::Nearby;
	let location = area.get().or(point.get()).filter(|_| nearby);
	let results = (!nearby || location.is_some())
		.then(|| Catalogue(navigation.clone(), filter, area, location, map.get()));
	let around = nearby.then(|| Nearby(point, area));
	// Below a map, so that searching one never moves it under a finger.
	let content = if map.get() && results.is_some() {
		[results, around]
	} else {
		[around, results]
	};
	chrome::Page::builder()
		.children(
			Fragment::new().with(
				View()
					.class("gap-2 sm:gap-4")
					.child(
						View()
							.class("flex-row items-center justify-between gap-2")
							.child(Heading(1, l10n.do_title()).class(format!(
								"flex-1 min-w-0 {} {} max-[360px]:text-2xl",
								theme::HEADLINE,
								theme::ink()
							)))
							.child(ViewSwitch(map)),
					)
					.child(Filters(filter, area))
					.children(content.into_iter().flatten()),
			),
		)
		.build()
}

/// Two views, two equal tabs: one row that never wraps, and the selected tab
/// is paper lifted off the soft track with the pen drawn around it.
#[component]
fn ViewSwitch(map: RwSignal<bool>) -> Element {
	let l = use_l10n();
	let choices = [(false, l.do_view_list()), (true, l.do_view_map())];
	View()
		.role(AriaRole::Group)
		.aria_label(l.do_view_label())
		// Two 48 point halves: the widest label and its padding are 44, so
		// the row holds at the phone width without a second line.
		.class("flex-row w-24 shrink-0 rounded-2xl")
		.class(theme::SOFT)
		.children(choices.map(|(value, label)| {
			let selected = map.get() == value;
			Pressable(label)
				.aria_pressed(selected)
				.class(
					"relative flex-1 min-h-11 max-w-full items-center justify-center px-2 py-2 rounded-2xl",
				)
				.class(theme::PRESS)
				.class(if selected {
					theme::paper()
				} else {
					String::new()
				})
				.on_press(move || map.set(value))
				.children(selected.then(tab_outline))
				.child(Text(label).class(format!("{} {}", theme::LABEL, theme::ink())))
		}))
}

/// The selected view's tab. The fill says which half; the ink around it says
/// so again in a shape, so the choice is never colour alone.
fn tab_outline() -> Element {
	Sketch::builder()
		.width(48.0)
		.height(44.0)
		.shapes(vec![Shape::RoundedRectangle {
			x: 2.5,
			y: 2.5,
			width: 43.0,
			height: 39.0,
			radii: [13.5; 4],
		}])
		.seed(124)
		.theme(theme::PEN)
		.class("absolute left-0 top-0")
		.build()
		.with_style(|style| {
			style.width = Dimension::Percent(1.0);
			style.height = Dimension::Percent(1.0);
		})
		.test_id("do-view-tab")
}

/// Do not issue a Nearby query before consent, or put a precise fix in the
/// session store or query cache. Match the server's public grid.
#[component]
fn Nearby(
	point: RwSignal<Option<MapCell>>,
	/// The part of the map someone searched instead.
	area: RwSignal<Option<MapCell>>,
) -> Element {
	let l10n = use_l10n();
	let locating = remember("do.locating", || false);
	let fault = remember("do.location_fault", || None::<LocationFault>);
	View()
		.class(theme::STACK)
		.child(chrome::Body(if area.get().is_some() {
			l10n.do_area_explain()
		} else {
			l10n.do_nearby_explain_body()
		}))
		.child(
			chrome::Quiet::builder()
				.label(if locating.get() {
					l10n.do_nearby_locating()
				} else {
					l10n.do_nearby_use_location()
				})
				.disabled(locating.get())
				.seed(121)
				.on_press(move || {
					let searched = area.get_untracked();
					locating.set(true);
					fault.set(None);
					Executor::spawn_local(async move {
						let found = crate::location::area().await.and_then(|fix| {
							MapCell::rounded(fix.latitude, fix.longitude)
								.ok_or(LocationFault::NotFound)
						});
						fault.set(found.err());
						// This place takes over from an earlier search, but not from
						// one that someone made while the phone looked for them.
						if area.get_untracked() == searched {
							area.set(None);
						}
						// What is near an earlier place says nothing about this one.
						point.set(found.ok());
						locating.set(false);
					});
				})
				.build(),
		)
		.children(
			fault
				.get()
				.map(|fault| chrome::Muted(fault.message(&l10n)).aria_live(Live::Polite)),
		)
		.children(
			fault
				.get()
				.filter(|fault| host::HAS_SETTINGS && fault.needs_settings())
				.map(|_| chrome::OpenSettings(123)),
		)
}

#[component]
fn Catalogue(
	navigation: Navigation,
	filter: RwSignal<ActionFilter>,
	area: RwSignal<Option<MapCell>>,
	location: Option<MapCell>,
	show_map: bool,
) -> Element {
	let l10n = use_l10n();
	let searched = location.is_some() && area.get().is_some();
	let search = map::Search {
		origin: location,
		area: searched,
		on_search: Arc::new(move |cell| {
			area.set(Some(cell));
			filter.set(ActionFilter::Nearby);
		}),
	};
	let location = location.map(MapCell::center);
	let selected = filter.get();
	let actions = use_rpc_query(move || ListAvailableActions {
		filter: selected.clone(),
		latitude: location.map(|point| point.0),
		longitude: location.map(|point| point.1),
	});
	if actions.is_error() {
		return chrome::Failed(
			l10n.do_load_failed_title(),
			l10n.dialog_retry(),
			move || {
				actions.refetch();
			},
		);
	}
	// The map stays while it is searched, and when nothing is found there.
	let on_map = show_map && searched;
	if actions.is_loading() {
		if on_map {
			return map::actions(navigation, search, None);
		}
		return chrome::Loading(l10n.do_loading());
	}
	if !on_map && actions.data().is_some_and(|rows| rows.is_empty()) {
		let (title, body) = match filter.get() {
			ActionFilter::All => {
				return View()
					.class(theme::STACK)
					.child(chrome::Empty(
						l10n.do_empty_title(),
						l10n.do_empty_body(),
						None,
					))
					.child(
						chrome::Primary::builder()
							.label(l10n.do_post_action())
							.on_press(post_action(navigation))
							.seed(122)
							.build(),
					);
			}
			ActionFilter::Nearby if searched => {
				(l10n.do_nearby_empty_title(), l10n.do_area_empty_body())
			}
			ActionFilter::Nearby => (l10n.do_nearby_empty_title(), l10n.do_nearby_empty_body()),
			_ => (l10n.do_filter_empty_title(), l10n.do_filter_empty_body()),
		};
		return chrome::Empty(title, body, Some(sketches::arrow_up(96.0, 84.0, 31)));
	}
	let mut list = View().class(theme::STACK);
	let mut pins = Vec::new();
	if show_map || location.is_some() {
		let selected = filter.get();
		let projection = use_rpc_query(move || ListActionMap {
			filter: selected.clone(),
			latitude: location.map(|point| point.0),
			longitude: location.map(|point| point.1),
		});
		if projection.is_error() {
			let failed = chrome::Failed(l10n.do_map_failed(), l10n.dialog_retry(), move || {
				projection.refetch();
			});
			if show_map {
				return failed;
			}
			list = list.child(failed);
		} else if show_map && projection.is_loading() {
			if on_map {
				return map::actions(navigation, search, None);
			}
			return chrome::Loading(l10n.do_loading());
		} else {
			pins = projection.data().unwrap_or_default();
		}
	}
	if show_map {
		let found = (actions.data().unwrap_or_default(), pins);
		return map::actions(navigation, search, Some(found));
	}
	list.child(
		For(
			move || actions.data().unwrap_or_default(),
			|card: &ActionCard| card.id.clone(),
			move |card| {
				let distance = pins
					.iter()
					.find(|pin| pin.action_id == card.id)
					// How far something is from a map's middle isn't how far
					// away it is.
					.filter(|_| !searched)
					.and_then(|pin| pin.distance_meters);
				CatalogueCard(navigation.clone(), card, distance, false)
			},
		)
		.class("grid grid-cols-1 md:grid-cols-2 items-stretch gap-3 shrink-0"),
	)
}

#[component]
fn Filters(filter: RwSignal<ActionFilter>, area: RwSignal<Option<MapCell>>) -> Element {
	let l10n = use_l10n();
	let chips = [
		(ActionFilter::All, l10n.do_filter_all()),
		(ActionFilter::Nearby, l10n.do_filter_nearby()),
		(ActionFilter::Place, l10n.do_filter_place()),
		(ActionFilter::Movement, l10n.do_filter_movement()),
		(ActionFilter::VenueCode, l10n.do_filter_venue_code()),
		(ActionFilter::Apps, l10n.do_filter_apps()),
	]
	.into_iter()
	.map(|(value, label)| FilterChip(filter, area, value, label))
	.collect::<Vec<_>>();
	View()
		.role(AriaRole::Group)
		.aria_label(l10n.do_filter_label())
		.class("flex flex-row flex-wrap gap-1 sm:gap-2")
		.children(Fragment::new().with(chips))
}

/// A soft pill that switches to ink when selected.
#[component]
fn FilterChip(
	filter: RwSignal<ActionFilter>,
	area: RwSignal<Option<MapCell>>,
	value: ActionFilter,
	label: impl Into<String>,
) -> Element {
	let selected = filter.get() == value;
	let label = label.into();
	let (background, text) = if selected {
		(
			tone_class("bg", verily_ink::INK_TONE),
			tone_class("text", verily_ink::PAPER),
		)
	} else {
		(theme::SOFT.to_owned(), theme::ink())
	};
	Pressable(label.clone())
		.aria_pressed(selected)
		.class(format!(
			"min-h-11 min-w-11 max-w-full items-center justify-center rounded-2xl px-3 py-2 sm:px-4 {} {}",
			background,
			theme::PRESS
		))
		.on_press(move || {
			area.set(None);
			filter.set(value.clone());
		})
		.child(Text(label).class(format!("{} {} text-center", theme::LABEL, text)))
}

/// What proof an action asks for. A server that names no kinds sends a count.
fn proof_kinds(proofs: &[CardProof], count: i64) -> Element {
	if proofs.is_empty() {
		return chrome::Label(use_l10n().do_proof_count(count));
	}
	View()
		.role(AriaRole::List)
		.class("flex-row flex-wrap gap-2")
		.children(proofs.iter().map(|proof| {
			View()
				.role(AriaRole::ListItem)
				.class(format!("rounded-full px-3 py-1 {}", theme::SOFT))
				.child(chrome::Label(step::kind_name(
					proof.kind,
					proof.counts_reps,
				)))
		}))
}

/// One action: its name, where, what proof, what it pays, and how far the
/// person already got.
#[component]
fn CatalogueCard(
	navigation: Navigation,
	card: ActionCard,
	distance: Option<i64>,
	preview: bool,
) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&card.id);
	let radius = (card.radius_meters > 0 && (!preview || card.place_name.is_empty()))
		.then(|| l10n.action_place_radius(card.radius_meters));
	let place = (!card.place_name.is_empty() || radius.is_some()).then(|| {
		View()
			.class("flex flex-row items-center gap-2")
			.child(sketches::pin(24.0, seed + 3))
			.child(
				View()
					.class("flex-1 min-w-0 gap-1")
					.child(Text(card.place_name.clone()).class(format!(
						"{} {}",
						theme::LABEL,
						theme::role_text(Role::Place)
					)))
					.children(radius.map(chrome::Muted)),
			)
	});
	let reward = (!card.reward_label.is_empty()).then(|| {
		let label = l10n.reward_in_escrow(&card.reward_label);
		View()
			.class(format!(
				"self-start flex-row items-center min-h-11 max-w-full gap-2 rounded-2xl px-3 py-2 {}",
				tone_class("bg", Role::Reward.wash())
			))
			.child(sketches::coin(24.0, seed + 5))
			.child(Text(label).class(format!("shrink min-w-0 {} {}", theme::LABEL, theme::ink())))
	});
	let id = card.id;
	let facts = format!("facts-{id}");
	let arrow = Sketch::builder()
		.width(32.0)
		.height(24.0)
		.shapes(vec![
			Shape::line((3.0, 13.0), (29.0, 11.0)).with_arrowhead(),
		])
		.seed(seed + 7)
		.theme(theme::PEN)
		.class("shrink-0")
		.build()
		.test_id(format!("entry-arrow-{id}"));
	let distance = distance.map(|meters| {
		chrome::Muted(match meters {
			0 => l10n.do_same_area().to_owned(),
			1..1000 => l10n.do_distance_meters(meters),
			_ => l10n.do_distance_kilometers(&(meters as f64 / 1000.0).to_string()),
		})
	});
	Pressable(card.title.clone())
		.aria_described_by([facts.clone()])
		.class(format!("w-full min-w-0 {}", theme::PRESS))
		.on_press(move || {
			navigation.navigate(Action { action: id.clone() });
		})
		.child(
			chrome::Card(
				seed,
				Fragment::new()
					.with(
						View()
							.class("flex-row items-center gap-2")
							.child(chrome::Title(card.title).class(if preview {
								"flex-1 min-w-0 max-md:text-lg"
							} else {
								"flex-1 min-w-0"
							}))
							.child(arrow),
					)
					.with(
						View()
							.id(facts)
							.class(if preview { "gap-1" } else { theme::STACK })
							.children(
								(!preview)
									.then(|| chrome::Muted(l10n.do_creator_by(&card.creator))),
							)
							.children(place)
							.children(distance)
							.children(
								(!preview).then(|| proof_kinds(&card.proofs, card.proof_count)),
							)
							.children(reward)
							.children(card.mine.map(|status| {
								chrome::Label(l10n.do_your_attempt(attempt::status_name(status)))
							})),
					),
			)
			.class(if preview {
				"max-md:py-2 max-md:px-3 max-md:gap-2"
			} else {
				"md:grow"
			}),
		)
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::model::AttemptStatus;
	use crate::model::ProofKind;
	use crate::partner_test::tester;

	fn card(proofs: Vec<CardProof>, mine: Option<AttemptStatus>) -> ActionCard {
		ActionCard {
			id: "squats".into(),
			title: "Ten squats at Speakers' Corner".into(),
			creator: "Ada".into(),
			place_name: "Hyde Park".into(),
			radius_meters: 100,
			proof_count: 3,
			reward_label: String::new(),
			proofs,
			mine,
		}
	}

	#[test]
	fn a_card_names_its_proof_and_how_far_the_person_got() {
		let proof = |kind, counts_reps| CardProof { kind, counts_reps };
		let shown = |card: ActionCard, preview| {
			tester(move || {
				CatalogueCard(
					Navigation::new(crate::Route::Do),
					card.clone(),
					None,
					preview,
				)
			})
			.tree()
		};
		let kinds = vec![
			proof(ProofKind::Presence, false),
			proof(ProofKind::Video, true),
			proof(ProofKind::Video, false),
		];
		let full = shown(
			card(kinds.clone(), Some(AttemptStatus::PendingReview)),
			false,
		);
		for text in [
			"Be there",
			"Reps on camera",
			"Video",
			"You: With a reviewer",
		] {
			assert!(full.contains(text), "{text} in {full}");
		}
		assert!(!full.contains("proof steps"));
		let fresh = shown(card(kinds, None), false);
		assert!(!fresh.contains("You:"), "{fresh}");
		assert!(fresh.contains("Be within 100 m of the pin"), "{fresh}");
		let mut pinless = card(Vec::new(), None);
		pinless.radius_meters = 0;
		let pinless = shown(pinless, false);
		assert!(pinless.contains("Hyde Park"), "{pinless}");
		assert!(!pinless.contains("Be within"), "{pinless}");
		// An older server sends only the number.
		let older = shown(card(Vec::new(), None), false);
		assert!(older.contains("3 proof steps"), "{older}");
	}
}
