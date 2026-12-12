//! The catalogue, `/do`: actions to do, each with its place and reward in
//! view before anyone starts.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Get;
use leptoskit::prelude::Pressable;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit::view;
use verily_ink::sketches;
use verily_ink::tone_class;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ActionCard;
use crate::model::ActionFilter;
use crate::ops::ListAvailableActions;
use crate::routes::Action;
use crate::routes::Navigation;
use crate::routes::NewAction;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;

/// The catalogue.
#[component]
pub fn Page(navigation: &Navigation) -> Element {
	let l10n = use_l10n();
	let filter = remember("do.filter", ActionFilter::all);
	let latitude = remember("do.latitude", || None::<f64>);
	let longitude = remember("do.longitude", || None::<f64>);
	let location_notice = remember("do.location_notice", String::new);
	let actions = use_rpc_query(move || ListAvailableActions {
		filter: filter.get(),
		latitude: latitude.get(),
		longitude: longitude.get(),
	});
	let post = navigation.clone();
	let navigation = navigation.clone();
	view! {
		<chrome::Page>
			<chrome::Heading text=l10n.do_title() body=l10n.do_subtitle() />
			<Filters filter=filter />
			<View class="shrink-0">
				{Show(
					move || filter.get() == ActionFilter::Nearby,
					move || {
						view! {
							<View class="gap-3 pb-3">
								<chrome::Body text=l10n.do_nearby_explain_body() />
								<chrome::Quiet
									label=l10n.do_nearby_use_location()
									seed=121
									on_press=move || {
										#[cfg(all(feature = "native", target_arch = "wasm32"))]
										{
											leptoskit::guest::spawn(async move {
												match crate::host::current_location().await {
													Some((lat, lon)) => {
														latitude.set(Some(lat));
														longitude.set(Some(lon));
														location_notice.set(String::new());
													}
													None => {
														location_notice
															.set(l10n.action_location_timed_out().to_owned());
													}
												}
											});
										}
										#[cfg(not(all(feature = "native", target_arch = "wasm32")))]
										{
											let _ = (latitude, longitude);
											location_notice.set(l10n.editor_location_off().to_owned());
										}
									}
								/>
							</View>
						}
					},
				)}
				{Show(
					move || filter.get() == ActionFilter::Nearby && !location_notice.get().is_empty(),
					move || view! { <View class="pb-3"><chrome::Muted text=location_notice.get() /></View> },
				)}
				{Show(
					move || actions.is_loading(),
					move || view! { <chrome::Loading text=l10n.do_loading() /> },
				)}
				{Show(
					move || actions.is_error(),
					move || {
						view! {
							<chrome::Failed
								title=l10n.do_load_failed_title()
								retry=l10n.dialog_retry()
								on_retry=move || {
									actions.refetch();
								}
							/>
						}
					},
				)}
				{Show(
					move || actions.data().is_some_and(|rows| rows.is_empty()),
					move || {
						let (title, body) = match filter.get() {
							ActionFilter::All => {
								let post = post.clone();
								return view! {
									<View class="gap-3">
										<chrome::Empty title=l10n.do_empty_title() body=l10n.do_empty_body() />
										<chrome::Primary
											label=l10n.do_post_action()
											on_press=move || post.navigate(NewAction)
											seed=122
										/>
									</View>
								};
							}
							ActionFilter::Nearby => (l10n.do_nearby_empty_title(), l10n.do_nearby_empty_body()),
							_ => (l10n.do_filter_empty_title(), l10n.do_filter_empty_body()),
						};
						view! {
							<chrome::Empty
								title=title
								body=body
								picture=sketches::arrow_up(96.0, 84.0, 31)
							/>
						}
					},
				)}
				{For(
					move || actions.data().unwrap_or_default(),
					|card: &ActionCard| card.id.clone(),
					move |card| view! { <CatalogueCard navigation=navigation.clone() card=card /> },
				).class("grid grid-cols-1 md:grid-cols-2 items-start gap-3 shrink-0")}
			</View>
		</chrome::Page>
	}
}

#[component]
fn Filters(filter: RwSignal<ActionFilter>) -> Element {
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
	.map(|(value, label)| view! { <FilterChip filter=filter value=value label=label /> })
	.collect::<Vec<_>>();
	view! { <View class="flex flex-row flex-wrap gap-1 sm:gap-2">{chips}</View> }
}

/// A soft pill that switches to ink when selected.
#[component]
fn FilterChip(
	filter: RwSignal<ActionFilter>,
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
	view! {
		<Pressable
			accessibility_label=label.clone()
			aria_pressed=selected
			class=format!(
				"min-h-11 min-w-11 max-w-full items-center justify-center rounded-2xl px-3 py-2 sm:px-4 {} {}",
				background, theme::PRESS
			)
			on:press=move || filter.set(value.clone())
		>
			<Text class=format!("{} {} text-center", theme::LABEL, text)>{label}</Text>
		</Pressable>
	}
}

/// One action: its name, where, how many proofs, and what it pays.
#[component]
fn CatalogueCard(navigation: Navigation, card: ActionCard) -> Element {
	let l10n = use_l10n();
	let seed = chrome::seed_for(&card.id);
	let radius = (card.radius_meters > 0).then(|| l10n.action_place_radius(card.radius_meters));
	let creator = l10n.do_creator_by(&card.creator);
	let place = (!card.place_name.is_empty() || radius.is_some()).then(|| {
		view! {
			<View class="flex flex-row items-center gap-2">
				{sketches::pin(24.0, seed + 3)}
				<View class="flex-1 min-w-0 gap-1">
					<Text class=format!("{} {}", theme::LABEL, theme::role_text(Role::Place))>
						{card.place_name.clone()}
					</Text>
					{radius.map(|radius| view! { <chrome::Muted text=radius /> })}
				</View>
			</View>
		}
	});
	let reward = (!card.reward_label.is_empty()).then(|| {
		let label = l10n.reward_in_escrow(&card.reward_label);
		view! {
			<View class=format!(
				"self-start flex-row items-center min-h-11 max-w-full gap-2 rounded-2xl px-3 py-2 {}",
				tone_class("bg", Role::Reward.wash())
			)>
				{sketches::coin(24.0, seed + 5)}
				<Text class=format!("shrink min-w-0 {} {}", theme::LABEL, theme::ink())>{label}</Text>
			</View>
		}
	});
	let title = card.title.clone();
	let id = card.id.clone();
	view! {
		<Pressable
			accessibility_label=title.clone()
			class=format!("w-full min-w-0 {}", theme::PRESS)
			on:press=move || {
				navigation.navigate(Action { action: id.clone() });
			}
		>
			<chrome::Card seed=seed>
				<View class="gap-1">
					<chrome::Title text=title />
					<chrome::Muted text=creator />
				</View>
				{place}
				<chrome::Label text=l10n.do_proof_count(card.proof_count) />
				{reward}
			</chrome::Card>
		</Pressable>
	}
}
