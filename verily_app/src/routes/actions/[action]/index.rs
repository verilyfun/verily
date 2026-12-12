//! One action, `/actions/:action`: what to do, where, the proof checklist,
//! and the reward already in escrow, then the way to start.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::For;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit::view;
use leptoskit_router::Route;
use verily_ink::sketches;

use crate::chrome;
use crate::chrome::Outcome;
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
	let begin = use_mutation(
		mutation_scope::<BeginAttempt>().with_on_success(move |args| {
			navigation.navigate(Capture {
				attempt: args.data.attempt_id,
				requirement: args.data.requirement_id,
			});
		}),
	);
	view! {
		<chrome::Page>
			<View class="shrink-0">
				{Show(
					move || detail.is_loading(),
					move || view! { <chrome::Loading text=l10n.action_loading() /> },
				)}
				{Show(
					move || detail.is_error(),
					move || {
						view! {
							<chrome::Failed
								title=l10n.action_load_failed_title()
								retry=l10n.dialog_retry()
								on_retry=move || {
									detail.refetch();
								}
							/>
						}
					},
				)}
				{Show(
					move || detail.data().is_none() && !detail.is_loading() && !detail.is_error(),
					move || view! { <chrome::Heading text=l10n.action_not_found_title() /> },
				)}
				{For(
					move || detail.data().into_iter().collect::<Vec<_>>(),
					|item: &ActionDetail| item.id.clone(),
					move |item| {
						let l10n = use_l10n();
						let id = item.id.clone();
						let seed = chrome::seed_for(&item.id);
						let place = (!item.place_name.is_empty() || item.radius_meters > 0).then(|| {
							view! {
								<View class="grow shrink basis-72 min-w-0">
									<Place
										name=item.place_name.clone()
										radius_meters=item.radius_meters
										seed=seed
									/>
								</View>
							}
						});
						let live = item.proofs.iter().all(|proof| proof.live);
						let proofs = item
							.proofs
							.iter()
							.enumerate()
							.map(|(index, proof)| {
								view! {
									<Proof proof=proof.clone() seed=seed + 20 + index as i64 * 2 />
								}
							})
							.collect::<Vec<_>>();
						view! {
							<View class=theme::STACK>
								<chrome::Heading text=item.title.clone() body=l10n.do_creator_by(&item.creator) />
								<chrome::Body text=item.summary.clone() />
								<View class="flex flex-row flex-wrap items-start gap-3">
									{place}
									<View class="grow shrink basis-80 min-w-0">
										<chrome::Card seed=seed + 11>
											<chrome::Title text=l10n.action_proof_heading() />
											{proofs}
											{live.then(|| view! { <chrome::Muted text=l10n.action_proof_intro() /> })}
										</chrome::Card>
									</View>
								</View>
								{item.rewarded.then(|| view! {
									<Reward label=item.reward_label.clone() funded=item.funded seed=seed + 13 />
								})}
								<chrome::Primary
									label=l10n.action_start()
									disabled=begin.is_pending()
									on_press=move || {
										begin.mutate(BeginAttempt {
											action_id: id.clone(),
										});
									}
									seed=seed + 17
								/>
							</View>
						}
					},
				)}
			</View>
		</chrome::Page>
	}
}

/// The place: a sketched map with the pin and the hatched radius, its name,
/// and how close to be. Coordinates are never shown.
#[component]
fn Place(name: String, radius_meters: i64, seed: i64) -> Element {
	let l10n = use_l10n();
	let radius = (radius_meters > 0).then(|| l10n.action_place_radius(radius_meters));
	// Both drawings are decorative inside a single labelled map.
	let map = radius.as_ref().map(|_| {
		view! {
			<View
				class="shrink-0"
				role=leptoskit::native::Role::Img
				aria_label=l10n.action_place_map_label(&name)
			>
				{sketches::compact_place_map(seed).class("sm:hidden")}
				{sketches::place_map(seed).class("max-sm:hidden")}
			</View>
		}
	});
	view! {
		<chrome::RoleCard role=Role::Place seed=seed + 1>
			<View class="flex flex-row-reverse sm:flex-col items-center gap-3">
				<View class="flex-row items-center gap-2 max-sm:flex-1 sm:w-full min-w-0">
					{radius.is_none().then(|| sketches::pin(24.0, seed + 3))}
					<View class="flex-1 min-w-0 gap-1">
						<chrome::Title text=name />
						{radius.map(|text| view! { <chrome::Body text=text /> })}
					</View>
				</View>
				{map}
			</View>
		</chrome::RoleCard>
	}
}

/// One proof step as a checklist row.
#[component]
fn Proof(proof: ProofNeed, seed: i64) -> Element {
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
	view! { <chrome::ProofRow text=proof.title outcome=Outcome::Open detail=kind seed=seed /> }
}

/// Only show an amount in escrow when the action has a funded reward.
#[component]
fn Reward(label: String, funded: bool, seed: i64) -> Element {
	let l10n = use_l10n();
	if !funded || label.is_empty() {
		return view! {
			<chrome::Card seed=seed>
				<chrome::Label text=l10n.editor_reward_heading() />
				<chrome::Body text=l10n.hub_reward_needs_funding() />
			</chrome::Card>
		};
	}
	view! {
		<chrome::RoleCard role=Role::Reward seed=seed>
			<View class="flex flex-row items-center gap-3">
				{sketches::coin(40.0, seed + 1)}
				<View class="flex-1 min-w-0 gap-1">
					<chrome::Label text=l10n.editor_reward_heading() />
					<Text class=format!("text-lg font-[var(--mono)] font-semibold max-w-full {}", theme::ink())>
						{l10n.reward_in_escrow(&label)}
					</Text>
				</View>
			</View>
		</chrome::RoleCard>
	}
}
