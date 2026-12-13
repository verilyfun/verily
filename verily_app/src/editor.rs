//! The action editor, shared by `/actions/new` and `/actions/:action/edit`:
//! starter templates, plain-language AI draft helper, multi-proof picker,
//! place radius + optional coordinates, reward escrow funding, pause/resume,
//! and rotating venue code generation.

use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Gesture;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::Text;
use leptoskit::prelude::TextArea;
use leptoskit::prelude::View;
use leptoskit::query::use_mutation;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_skribble::WiredCheckbox;
use leptoskit_skribble::WiredDivider;
use leptoskit_skribble::WiredRadio;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::ActionTemplateItem;
use crate::model::DraftInput;
use crate::model::ProofKind;
use crate::ops::CreateQrChallenge;
use crate::ops::DraftActionFromPrompt;
use crate::ops::GetDraft;
use crate::ops::ListTemplates;
use crate::ops::PauseAction;
use crate::ops::PublishAction;
use crate::ops::SaveAction;
use crate::state::remember;
use crate::theme;
use crate::theme::Role;
use crate::wallet;

/// The radius every new action starts with, in metres.
const RADIUS_METERS: i64 = 100;

/// Keep the saved distance available even after trying a different preset.
fn radius_options(saved: Option<i64>, selected: i64) -> Vec<i64> {
	let mut meters = vec![50, RADIUS_METERS, 250, 500, selected];
	meters.extend(saved);
	meters.sort_unstable();
	meters.dedup();
	meters
}

/// Optional drafting aids. Closing one leaves every input intact.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Starter {
	Prompt,
	Templates,
}

fn section(number: usize, title: &str, seed: i64) -> Element {
	View()
		.class("flex flex-row items-center gap-3")
		.child(sketches::step_number(number, seed))
		.child(
			View()
				.class("flex-1 min-w-0")
				.child(chrome::Title(title.to_owned())),
		)
}

/// The same inset and focus target as chrome::Field, with room for several lines.
fn instructions(summary: RwSignal<String>) -> Element {
	let label = use_l10n().editor_description_label();
	let focus = FocusRequest::new();
	let input = TextArea()
		.focus_on(focus)
		.class(theme::INPUT)
		.class("h-28 leading-[1.45]")
		.class(theme::ink())
		.aria_label(label)
		.value(summary.get())
		.on_change(move |next: &str| summary.set(next.to_owned()));
	View()
		.class("w-full min-w-0 gap-2")
		.child(
			Text(label)
				.class(format!("{} {}", theme::LABEL, theme::ink()))
				.aria_hidden(true),
		)
		.child(
			View()
				.class(theme::FRAME)
				.gesture(Gesture::tap().on_end(move |_| focus.request()))
				.child(input),
		)
}

/// Writes a new draft, or edits `draft` when there is one.
#[component]
pub fn Editor(draft: Option<String>) -> Element {
	let l10n = use_l10n();
	let key = format!("editor.{}", draft.as_deref().unwrap_or("new"));
	let title = remember(&format!("{key}.title"), String::new);
	let summary = remember(&format!("{key}.summary"), String::new);
	let place = remember(&format!("{key}.place"), String::new);
	let radius = remember(&format!("{key}.radius"), || RADIUS_METERS);
	let lat_input = remember(&format!("{key}.lat"), String::new);
	let lon_input = remember(&format!("{key}.lon"), String::new);
	let reward = remember(&format!("{key}.reward"), String::new);
	let proofs = remember(&format!("{key}.proofs"), || vec![ProofKind::Photo]);
	let prompt_text = remember(&format!("{key}.prompt"), String::new);
	let venue_code = remember(&format!("{key}.venue_code"), String::new);
	let paused = remember(&format!("{key}.paused"), || false);
	let notice = remember(&format!("{key}.notice"), String::new);
	let hydrated = remember(&format!("{key}.hydrated"), || false);
	let is_new = draft.is_none();
	let saved_id = remember(&format!("{key}.saved"), move || draft.clone());

	let existing = use_rpc_query(move || GetDraft {
		action_id: saved_id.get().unwrap_or_default(),
	});
	let saved = existing.data();
	let saved_radius = saved.as_ref().map(|draft| draft.radius_meters);
	if !is_new
		&& !hydrated.get()
		&& let Some(loaded) = saved
	{
		title.set(loaded.title);
		summary.set(loaded.summary);
		place.set(loaded.place_name);
		radius.set(loaded.radius_meters);
		lat_input.set(
			loaded
				.latitude
				.map(|v| format!("{v:.6}"))
				.unwrap_or_default(),
		);
		lon_input.set(
			loaded
				.longitude
				.map(|v| format!("{v:.6}"))
				.unwrap_or_default(),
		);
		reward.set(loaded.reward_amount);
		if !loaded.proofs.is_empty() {
			proofs.set(loaded.proofs);
		}
		hydrated.set(true);
	}

	let starter = remember(&format!("{key}.starter"), || None::<Starter>);
	let templates = use_rpc_query(|| ListTemplates {});

	let ai_draft = use_mutation(
		mutation_scope::<DraftActionFromPrompt>()
			.with_on_success(move |args| {
				let suggested = args.data.draft;
				title.set(suggested.title);
				summary.set(suggested.summary);
				place.set(suggested.place_name);
				radius.set(suggested.radius_meters.max(10));
				if !suggested.proofs.is_empty() {
					proofs.set(suggested.proofs);
				}
				notice.set(l10n.editor_draft_ready().to_owned());
			})
			.with_on_error(move |_| {
				notice.set(l10n.editor_prompt_too_short().to_owned());
			}),
	);

	let publish = use_mutation(
		mutation_scope::<PublishAction>().with_on_success(move |args| {
			notice.set(if args.data.is_live() {
				l10n.editor_published().to_owned()
			} else {
				l10n.editor_fund_first().to_owned()
			});
		}),
	);
	let save = use_mutation(mutation_scope::<SaveAction>().with_on_success(move |args| {
		saved_id.set(Some(args.data.id));
		notice.set(l10n.editor_saved().to_owned());
	}));
	let pause = use_mutation(
		mutation_scope::<PauseAction>().with_on_success(move |args| {
			paused.set(args.data.paused);
			notice.set(if args.data.paused {
				l10n.editor_status_paused().to_owned()
			} else {
				l10n.editor_status_live().to_owned()
			});
		}),
	);
	let qr = use_mutation(
		mutation_scope::<CreateQrChallenge>()
			.with_on_success(move |args| {
				venue_code.set(args.data.code);
			})
			.with_on_error(move |_| {
				notice.set(l10n.venue_code_failed().to_owned());
			}),
	);

	let (heading, subtitle) = if saved_id.get().is_some() {
		(l10n.editor_edit_title(), l10n.editor_edit_subtitle())
	} else {
		(l10n.editor_new_title(), l10n.editor_new_subtitle())
	};

	let all_kinds = [
		(ProofKind::Photo, l10n.do_proof_photo()),
		(ProofKind::Video, l10n.do_proof_video()),
		(ProofKind::Audio, l10n.do_proof_audio()),
		(ProofKind::Presence, l10n.do_proof_place()),
		(ProofKind::Movement, l10n.do_proof_movement()),
		(ProofKind::VenueCode, l10n.do_proof_venue_code()),
	];
	let proof_choices = all_kinds
		.into_iter()
		.enumerate()
		.map(|(idx, (kind, label))| {
			let selected = proofs.get().contains(&kind);
			WiredCheckbox::builder()
				.label(label)
				.checked(selected)
				.theme(theme::PEN)
				.class("grow shrink basis-44 min-w-0")
				.seed(240 + idx as i64)
				.on_toggle(move |_| {
					let mut current = proofs.get();
					if let Some(pos) = current.iter().position(|k| *k == kind) {
						if current.len() > 1 {
							current.remove(pos);
						}
					} else {
						current.push(kind);
					}
					proofs.set(current);
				})
				.build()
		})
		.collect::<Vec<_>>();

	let selected_radius = radius.get();
	let radius_choices = radius_options(saved_radius, selected_radius)
		.into_iter()
		.enumerate()
		.map(|(idx, meters)| {
			WiredRadio::builder()
				.label(meters.to_string())
				.theme(theme::PEN)
				.class("grow shrink basis-28 min-w-0 font-[var(--mono)] font-semibold")
				.selected(selected_radius == meters)
				.seed(260 + idx as i64)
				.on_select(move || radius.set(meters))
				.build()
		})
		.collect::<Vec<_>>();

	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(heading, Some(subtitle.into())))
				.with(is_new.then(|| {
					View()
						.child(
							View()
								.class("pb-2")
								.child(chrome::Label(l10n.action_proof_optional())),
						)
						.child(
							View().class(theme::ROW).children(
								[
									(Starter::Prompt, l10n.editor_prompt_label()),
									(Starter::Templates, l10n.editor_templates_heading()),
								]
								.into_iter()
								.enumerate()
								.map(|(index, (aid, label))| {
									let open = starter.get() == Some(aid);
									chrome::Choice::builder()
										.label(label)
										.selected(open)
										.seed(191 + index as i64)
										.on_press(move || starter.set((!open).then_some(aid)))
										.build()
								})
								.collect::<Vec<_>>(),
							),
						)
						.child(Show(
							move || starter.get() == Some(Starter::Prompt),
							move || {
								chrome::Card(
									197,
									Fragment::new()
										.with(
											chrome::Field::builder()
												.label(l10n.editor_prompt_label())
												.placeholder(l10n.editor_prompt_hint())
												.value(prompt_text.get())
												.on_change(move |next| {
													prompt_text.set(next.to_owned())
												})
												.seed(198)
												.build(),
										)
										.with(chrome::Muted(l10n.editor_prompt_help()))
										.with(
											chrome::Quiet::builder()
												.label(l10n.editor_prompt_action())
												.disabled(ai_draft.is_pending())
												.on_press(move || {
													let p = prompt_text.get();
													if p.trim().len() < 8 {
														notice.set(
															l10n.editor_prompt_too_short()
																.to_owned(),
														);
														return;
													}
													ai_draft.mutate(DraftActionFromPrompt {
														prompt: p,
													});
												})
												.seed(199)
												.build(),
										),
								)
								.class("mt-3")
							},
						))
						.child(Show(
							move || starter.get() == Some(Starter::Templates),
							move || {
								chrome::Card(
									195,
									Fragment::new().with(
										View()
											.child(Show(
												move || templates.is_loading(),
												move || {
													chrome::Loading(l10n.editor_templates_loading())
												},
											))
											.child(Show(
												move || templates.is_error(),
												move || {
													chrome::Muted(l10n.editor_templates_failed())
												},
											))
											.child(
												For(
													move || templates.data().unwrap_or_default(),
													|tpl: &ActionTemplateItem| tpl.id.clone(),
													move |tpl| {
														let label = tpl.title.clone();
														let seed = chrome::seed_for(&tpl.id);
														chrome::Quiet::builder()
															.label(label)
															.seed(seed)
															.on_press(move || {
																title.set(tpl.title.clone());
																summary.set(tpl.summary.clone());
																place.set(tpl.place_name.clone());
																radius
																	.set(tpl.radius_meters.max(10));
																if !tpl.proofs.is_empty() {
																	proofs.set(tpl.proofs.clone());
																}
																starter.set(None);
																notice.set(
																	l10n.editor_draft_ready()
																		.to_owned(),
																);
															})
															.build()
															.class(
																"grow shrink basis-56 min-w-0 max-w-full",
															)
													},
												)
												.class("flex flex-row flex-wrap gap-3"),
											),
									),
								)
								.class("mt-3")
							},
						))
				}))
				.with(
					View()
						.class("flex flex-row flex-wrap items-start gap-6")
						.child(
							View()
								.class("flex flex-col grow shrink basis-80 min-w-0 gap-3")
								.child(chrome::Card(
									201,
									Fragment::new()
										.with(section(1, l10n.editor_basics_heading(), 202))
										.with(
											chrome::Field::builder()
												.label(l10n.editor_title_label())
												.value(title.get())
												.on_change(move |next| title.set(next.to_owned()))
												.seed(203)
												.build(),
										)
										.with(instructions(summary)),
								))
								.child(chrome::RoleCard(
									Role::Place,
									207,
									Fragment::new()
										.with(section(2, l10n.welcome_promise_place_title(), 208))
										.with(
											View()
												.class("items-center")
												.child(sketches::place_map(209)),
										)
										.with(
											chrome::Field::builder()
												.label(l10n.editor_place_pin())
												.value(place.get())
												.on_change(move |next| place.set(next.to_owned()))
												.seed(211)
												.build(),
										)
										.with(Text(l10n.editor_radius(selected_radius)).class(
											format!(
												"text-sm font-[var(--mono)] font-semibold {}",
												theme::ink()
											),
										))
										.with(
											View()
												.class("flex flex-row flex-wrap gap-2")
												.role(leptoskit::native::Role::RadioGroup)
												.aria_label(l10n.editor_radius_semantic())
												.children(Fragment::new().with(radius_choices)),
										)
										.with(
											View()
												.class(theme::ROW)
												.child(
													View()
														.class("grow shrink basis-36 min-w-0")
														.child(
															chrome::Field::builder()
																.label(l10n.editor_latitude_label())
																.value(lat_input.get())
																.on_change(move |next| {
																	lat_input
																		.set(next.trim().to_owned())
																})
																.seed(212)
																.build(),
														),
												)
												.child(
													View()
														.class("grow shrink basis-36 min-w-0")
														.child(
															chrome::Field::builder()
																.label(
																	l10n.editor_longitude_label(),
																)
																.value(lon_input.get())
																.on_change(move |next| {
																	lon_input
																		.set(next.trim().to_owned())
																})
																.seed(214)
																.build(),
														),
												),
										),
								)),
						)
						.child(
							View()
								.class("flex flex-col grow shrink basis-80 min-w-0")
								.child(chrome::Card(
									213,
									Fragment::new()
										.with(section(3, l10n.editor_proof_heading(), 215))
										.with(chrome::Muted(l10n.editor_proof_help()))
										.with(
											View()
												.class("flex flex-row flex-wrap gap-x-3 gap-y-1")
												.children(Fragment::new().with(proof_choices)),
										),
								))
								.child(
									View().class("pt-3").child(chrome::RoleCard(
										Role::Reward,
										217,
										Fragment::new()
											.with(
												View()
													.class("flex flex-row items-center gap-3")
													.child(View().class("flex-1 min-w-0").child(
														section(
															4,
															l10n.editor_reward_heading(),
															218,
														),
													))
													.child(sketches::coin(32.0, 219)),
											)
											.with(
												chrome::Field::builder()
													.label(l10n.editor_reward_amount_label())
													.value(reward.get())
													.on_change(move |next| {
														reward.set(next.to_owned())
													})
													.seed(221)
													.build(),
											)
											.with(
												View()
													.child(chrome::Body(l10n.editor_reward_help()))
													.child(Show(
														move || {
															saved_id.get().is_some()
																&& !reward.get().trim().is_empty()
														},
														move || {
															chrome::Quiet::builder()
																.label(l10n.hub_fund())
																.on_press(move || {
																	if let Some(action_id) =
																		saved_id.get()
																	{
																		wallet::begin_fund_escrow(
																			action_id,
																			move |res| {
																				match res {
																				Ok(()) => notice.set(l10n.hub_reward_funded().to_owned()),
																				Err(wallet::LinkFault::Unsupported) => {
																					notice.set(l10n.me_wallet_unsupported().to_owned());
																				}
																				Err(_) => {
																					notice.set(l10n.me_wallet_failure_failed().to_owned());
																				}
																			}
																			},
																		);
																	}
																})
																.seed(222)
																.build()
																.class("mt-3")
														},
													)),
											),
									)),
								)
								.child(Show(
									move || saved_id.get().is_some(),
									move || {
										chrome::Card(
											227,
											Fragment::new()
												.with(chrome::Title(l10n.venue_code_title()))
												.with(chrome::Muted(l10n.venue_code_body()))
												.with(
													View()
														.child(
															chrome::Quiet::builder()
																.label(l10n.venue_code_new())
																.disabled(qr.is_pending())
																.on_press(move || {
																	if let Some(action_id) =
																		saved_id.get()
																	{
																		qr.mutate(
																			CreateQrChallenge {
																				action_id,
																				ttl_seconds: Some(
																					300,
																				),
																			},
																		);
																	}
																})
																.seed(229)
																.build(),
														)
														.child(Show(
															move || !venue_code.get().is_empty(),
															move || {
																Text(venue_code.get()).class(
																	format!(
																		"mt-3 text-xl font-[var(--mono)] font-semibold {}",
																		theme::ink()
																	),
																)
															},
														)),
												),
										)
										.class("mt-3")
									},
								)),
						),
				)
				.with(
					View()
						.child(Show(
							move || !notice.get().is_empty(),
							move || chrome::Body(notice.get()).class("mb-3"),
						))
						.child(
							View()
								.class("flex flex-row flex-wrap items-center gap-3")
								.child(
									View().class("grow shrink basis-36 min-w-0").child(
										chrome::Primary::builder()
											.label(l10n.editor_save())
											.disabled(save.is_pending())
											.on_press(move || {
												let latitude =
													lat_input.get().trim().parse::<f64>().ok();
												let longitude =
													lon_input.get().trim().parse::<f64>().ok();
												let draft = DraftInput {
													id: saved_id.get(),
													title: title.get(),
													summary: summary.get(),
													place_name: place.get(),
													radius_meters: radius.get(),
													reward_amount: reward.get(),
													proofs: proofs.get(),
													latitude,
													longitude,
												};
												if !draft.ready_to_save() {
													notice.set(
														l10n.editor_field_required().to_owned(),
													);
													return;
												}
												save.mutate(SaveAction { draft });
											})
											.seed(223)
											.build(),
									),
								)
								.child(
									chrome::Quiet::builder()
										.label(l10n.editor_publish())
										.disabled(publish.is_pending())
										.on_press(move || {
											let Some(action_id) = saved_id.get() else {
												notice.set(l10n.editor_fund_first().to_owned());
												return;
											};
											publish.mutate(PublishAction { action_id });
										})
										.seed(225)
										.build(),
								),
						)
						.child(Show(
							move || saved_id.get().is_some(),
							move || {
								let label = if paused.get() {
									l10n.hub_publish()
								} else {
									l10n.hub_pause()
								};
								View()
									.class("mt-3 gap-3")
									.child(
										WiredDivider::builder().theme(theme::PEN).seed(230).build(),
									)
									.child(
										View()
											.class(
												"flex flex-row flex-wrap items-center justify-end gap-3",
											)
											.children(paused.get().then(|| {
												chrome::Muted(l10n.action_creator_paused())
											}))
											.child(
												chrome::Quiet::builder()
													.label(label)
													.disabled(pause.is_pending())
													.on_press(move || {
														if let Some(action_id) = saved_id.get() {
															pause.mutate(PauseAction {
																action_id,
																paused: !paused.get(),
															});
														}
													})
													.seed(231)
													.build(),
											),
									)
							},
						)),
				),
		)
		.build()
}

#[cfg(test)]
mod tests {
	use super::radius_options;

	#[test]
	fn radius_presets_include_saved_and_selected_values_once() {
		assert_eq!(radius_options(Some(100), 100), [50, 100, 250, 500]);
		assert_eq!(radius_options(Some(150), 150), [50, 100, 150, 250, 500]);
		assert_eq!(radius_options(Some(150), 250), [50, 100, 150, 250, 500]);
		assert_eq!(radius_options(None, 80), [50, 80, 100, 250, 500]);
		assert_eq!(
			radius_options(Some(0), 50_000),
			[0, 50, 100, 250, 500, 50_000]
		);
	}
}
