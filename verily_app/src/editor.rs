//! The action editor, shared by `/actions/new` and `/actions/:action/edit`:
//! starter templates, plain-language AI draft helper, multi-proof picker,
//! place radius + optional coordinates, reward escrow funding, pause/resume,
//! and rotating venue code generation.

mod place;
mod rules;
mod schedule;
mod venue_code;

pub(crate) use rules::check_name;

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
use leptoskit::rpc::client::action_scope;
use leptoskit::rpc::client::mutation_scope;
use leptoskit::rpc::client::use_rpc_query;
use leptoskit_skribble::WiredCheckbox;
use leptoskit_skribble::WiredDivider;
use verily_ink::sketches;

use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::ActionTemplateItem;
use crate::model::DraftFunding;
use crate::model::DraftInput;
use crate::model::PhoneMotion;
use crate::model::ProofKind;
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

/// Why there is no draft, in words that say what to do next.
fn draft_error(code: &str, l10n: &L10n) -> &'static str {
	match code {
		"draftingPaused" | "draftingUnavailable" => l10n.editor_draft_unavailable(),
		"draftAllowanceUsed" => l10n.editor_draft_allowance_used(),
		"draftsRunning" => l10n.editor_drafts_running(),
		"promptRefused" => l10n.editor_draft_refused(),
		_ => l10n.editor_draft_failed(),
	}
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
	let pin = place::Pin::new(&key);
	let reward = remember(&format!("{key}.reward"), String::new);
	let schedule = schedule::Schedule::new(&key);
	let proofs = remember(&format!("{key}.proofs"), || vec![ProofKind::Photo]);
	let rules = rules::Forms::remember(&key);
	let motion = remember(&format!("{key}.motion"), || None::<PhoneMotion>);
	let keep_motion = remember(&format!("{key}.keep_motion"), || false);
	let prompt_text = remember(&format!("{key}.prompt"), String::new);
	let saved_venue = remember(&format!("{key}.saved_venue"), || None::<String>);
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
		saved_venue.set(
			loaded
				.proofs
				.contains(&ProofKind::VenueCode)
				.then(|| title.get()),
		);
		rules.load(loaded.proof_rules, true);
		pin.load(loaded.latitude, loaded.longitude);
		if let Some(terms) = loaded.schedule {
			schedule.load(loaded.reward_amount.clone(), terms);
		}
		reward.set(loaded.reward_amount);
		keep_motion.set(loaded.motion.is_none() && loaded.proofs.contains(&ProofKind::Movement));
		motion.set(loaded.motion);
		if !loaded.proofs.is_empty() {
			proofs.set(loaded.proofs);
		}
		hydrated.set(true);
	}

	let starter = remember(&format!("{key}.starter"), || None::<Starter>);
	let templates = use_rpc_query(|| ListTemplates {});

	let ai_draft = use_mutation(
		action_scope::<DraftActionFromPrompt>()
			.with_on_success(move |args| {
				let suggested = args.data.draft;
				title.set(suggested.title);
				summary.set(suggested.summary);
				place.set(suggested.place_name);
				radius.set(suggested.radius_meters);
				pin.load(suggested.latitude, suggested.longitude);
				rules.load(suggested.proof_rules, false);
				motion.set(suggested.motion);
				schedule.suggest(suggested.schedule);
				if !suggested.proofs.is_empty() {
					proofs.set(suggested.proofs);
				}
				notice.set(l10n.editor_draft_ready().to_owned());
			})
			.with_on_error(move |args| {
				notice.set(draft_error(args.error.message(), &l10n).to_owned());
			}),
	);

	let show_error = move |message: &str| {
		notice.set(
			match message {
				"unsafeText" => l10n.error_action_unsafe_text(),
				"appUnavailable" => l10n.editor_app_missing(),
				"invalidTimeZone" => l10n.editor_time_zone_help(),
				"invalidScheduleDate" => l10n.editor_schedule_dates(),
				"invalidActionWindow" => l10n.editor_closes_before_opens(),
				"invalidCapacity" => l10n.editor_whole_number_invalid(),
				"rewardTermsLocked" => l10n.editor_reward_locked(),
				_ => l10n.error_action_invalid(),
			}
			.to_owned(),
		);
	};
	let publish = use_mutation(
		mutation_scope::<PublishAction>()
			.with_on_error(move |args| show_error(args.error.message()))
			.with_on_success(move |args| {
				notice.set(if args.data.is_live() {
					l10n.editor_published().to_owned()
				} else {
					l10n.editor_fund_first().to_owned()
				});
			}),
	);
	let save = crate::state::mutation(
		&format!("{key}.save"),
		mutation_scope::<SaveAction>()
			.with_on_error(move |args| show_error(args.error.message()))
			.with_on_success(move |args| {
				let draft = args.variables.draft;
				saved_venue.set(
					draft
						.proofs
						.contains(&ProofKind::VenueCode)
						.then_some(draft.title),
				);
				schedule
					.saved
					.set(draft.schedule.map(|terms| (draft.reward_amount, terms)));
				saved_id.set(Some(args.data.id));
				notice.set(l10n.editor_saved().to_owned());
			}),
	);
	let fund = move || {
		let Some(action_id) = saved_id.get() else {
			return;
		};
		if save.is_pending() || !schedule.can_fund(&reward.get(), &l10n) {
			return;
		}
		schedule.pending.set(true);
		wallet::begin_fund_escrow(action_id, move |result| {
			schedule.pending.set(false);
			let message = match result {
				Ok(()) => {
					schedule.funding.set(DraftFunding::Locked);
					l10n.hub_reward_funded()
				}
				Err(wallet::LinkFault::Unsupported) => l10n.me_wallet_unsupported(),
				Err(_) => l10n.me_wallet_failure_failed(),
			};
			notice.set(message.to_owned());
		});
	};
	let pause = use_mutation(
		mutation_scope::<PauseAction>()
			.with_on_error(move |args| show_error(args.error.message()))
			.with_on_success(move |args| {
				paused.set(args.data.paused);
				notice.set(if args.data.paused {
					l10n.editor_status_paused().to_owned()
				} else {
					l10n.editor_status_live().to_owned()
				});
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
		(ProofKind::Movement, l10n.do_proof_motion()),
		(ProofKind::VenueCode, l10n.do_proof_venue_code()),
		(ProofKind::App, l10n.do_proof_app()),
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
						current.remove(pos);
					} else if current.contains(&ProofKind::App) {
						notice.set(l10n.editor_proof_app_only().to_owned());
						return;
					} else if kind == ProofKind::App && !current.is_empty() {
						notice.set(l10n.editor_proof_phone_only().to_owned());
						return;
					} else if current.len() >= 5 {
						notice.set(l10n.editor_proof_max_reached().to_owned());
						return;
					} else {
						current.push(kind);
					}
					proofs.set(current);
					notice.set(String::new());
				})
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
													if p.trim().chars().count() < 20 {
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
																radius.set(tpl.radius_meters);
																pin.load(None, None);
																rules.load(
																	tpl.proof_rules.clone(),
																	false,
																);
																motion.set(tpl.motion);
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
										.with(pin.fields(radius, saved_radius)),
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
										)
										.with(
											View().class(theme::STACK).children(
												proofs
													.get()
													.into_iter()
													.map(|kind| rules.fields(kind))
													.collect::<Vec<_>>(),
											),
										)
										.with(
											proofs
												.get()
												.contains(&ProofKind::Movement)
												.then(|| motion_picker(motion, keep_motion.get())),
										),
								))
								.child(schedule.timing().class("mt-3"))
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
															5,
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
													.disabled(schedule.locked())
													.on_change(move |next| {
														reward.set(next.to_owned())
													})
													.seed(221)
													.build(),
											)
											.with(
												(!reward.get().trim().is_empty())
													.then(|| schedule.reward()),
											)
											.with(chrome::Body(l10n.editor_reward_help()))
											.with(if schedule.locked() {
												Some(chrome::Muted(l10n.editor_reward_locked()))
											} else if !reward.get().trim().is_empty()
												&& !schedule.can_fund(&reward.get(), &l10n)
											{
												Some(chrome::Muted(
													l10n.editor_save_before_funding(),
												))
											} else {
												None
											})
											.with(Show(
												move || {
													saved_id.get().is_some()
														&& !reward.get().trim().is_empty()
														&& schedule.funding.get()
															!= DraftFunding::Locked
												},
												move || {
													chrome::Quiet::builder()
														.label(l10n.hub_fund())
														.disabled(
															save.is_pending()
																|| !schedule
																	.can_fund(&reward.get(), &l10n),
														)
														.on_press(fund)
														.seed(222)
														.build()
												},
											)),
									)),
								)
								.children(saved_venue.get().and_then(|saved_title| {
									venue_code::card(saved_id.get(), &proofs.get(), &saved_title)
										.map(|card| card.class("mt-3"))
								})),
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
											.disabled(
												schedule.locked()
													|| pin.locating()
													|| save.is_pending()
													|| (!is_new && !hydrated.get()),
											)
											.on_press(move || {
												if proofs.get().is_empty() {
													notice.set(l10n.editor_proof_none().to_owned());
													return;
												}
												let proof_rules = match rules.finish(&proofs.get())
												{
													Ok(rules) => rules,
													Err(message) => {
														notice.set(message.to_owned());
														return;
													}
												};
												let phone =
													proofs.get().contains(&ProofKind::Movement);
												if phone
													&& motion.get().is_none()
													&& !keep_motion.get()
												{
													notice.set(
														l10n.editor_motion_choose().to_owned(),
													);
													return;
												}
												let terms = match schedule.for_save(
													!reward.get().trim().is_empty(),
													&l10n,
												) {
													Ok(terms) => terms,
													Err(message) => {
														notice.set(message);
														return;
													}
												};
												let (latitude, longitude) = match pin.for_save(
													proofs.get().contains(&ProofKind::Presence),
													radius.get(),
													&l10n,
												) {
													Ok(point) => point.unzip(),
													Err(message) => {
														notice.set(message.to_owned());
														return;
													}
												};
												let draft = DraftInput {
													id: saved_id.get(),
													title: title.get(),
													summary: summary.get(),
													place_name: place.get(),
													radius_meters: radius.get(),
													reward_amount: reward.get(),
													schedule: Some(terms),
													proofs: proofs.get(),
													proof_rules,
													motion: if phone { motion.get() } else { None },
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
										.disabled(
											publish.is_pending()
												|| save.is_pending()
												|| schedule.pending.get()
												|| saved_id.get().is_none(),
										)
										.on_press(move || {
											if let Some(action_id) = saved_id.get() {
												publish.mutate(PublishAction { action_id });
											}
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

fn motion_picker(motion: RwSignal<Option<PhoneMotion>>, keep_existing: bool) -> Element {
	use PhoneMotion::{Rotation, Shake, Stillness};
	let l10n = use_l10n();
	let current = motion.get();
	let choices = [
		(l10n.editor_motion_rotation(), Rotation { repetitions: 1 }),
		(l10n.editor_motion_shake(), Shake { repetitions: 1 }),
		(l10n.editor_motion_stillness(), Stillness { seconds: 1 }),
	]
	.into_iter()
	.enumerate()
	.map(|(index, (label, target))| {
		let selected = current
			.is_some_and(|value| std::mem::discriminant(&value) == std::mem::discriminant(&target));
		chrome::Choice::builder()
			.label(label)
			.selected(selected)
			.on_press(move || {
				if !selected {
					motion.set(Some(target));
				}
			})
			.seed(270 + index as i64)
			.build()
	})
	.collect::<Vec<_>>();
	let picker = View()
		.class(theme::STACK)
		.child(View().class(theme::ROW).children(choices));
	let Some(target) = current else {
		return picker.child(chrome::Muted(if keep_existing {
			l10n.editor_motion_keep()
		} else {
			l10n.editor_motion_choose()
		}));
	};
	let step = |increase| {
		let adjust = |value: u32| if increase { value + 1 } else { value - 1 };
		let next = match target {
			Rotation { repetitions } => Rotation {
				repetitions: adjust(repetitions),
			},
			Shake { repetitions } => Shake {
				repetitions: adjust(repetitions),
			},
			Stillness { seconds } => Stillness {
				seconds: adjust(seconds),
			},
		};
		chrome::Quiet::builder()
			.label(if increase {
				l10n.editor_motion_more()
			} else {
				l10n.editor_motion_fewer()
			})
			.disabled(!next.is_valid())
			.on_press(move || motion.set(Some(next)))
			.seed(if increase { 275 } else { 274 })
			.build()
	};
	picker
		.child(chrome::Body(match target {
			Rotation { repetitions } => l10n.capture_motion_target_rotation(
				i64::from(repetitions),
				l10n.capture_motion_axis_yaw(),
			),
			Shake { repetitions } => l10n.capture_motion_target_shake(i64::from(repetitions)),
			Stillness { seconds } => l10n.capture_motion_target_stillness(i64::from(seconds)),
		}))
		.child(
			View()
				.class(theme::ROW)
				.child(step(false))
				.child(step(true)),
		)
}

#[cfg(test)]
mod tests {
	use leptoskit::native::Role;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::{Finder, WidgetTester};

	use crate::l10n::L10n;
	use crate::{Navigation, Route, Shared};

	#[test]
	fn empty_and_filled_fields_keep_their_names_visible_above_the_input() {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::NewAction);
		// Keep the full form in view at phone width, including the conditional terms.
		let mut ui = WidgetTester::new(
			move || {
				owner.cleanup();
				owner.with(|| crate::route(&shared, &nav))
			},
			320.0,
			6000.0,
		)
		.unwrap();
		let l = L10n::new(&[]);
		let input = |label| Finder::aria_role(Role::TextBox, label);
		ui.tap(&Finder::aria_role(Role::Button, l.editor_prompt_label()))
			.unwrap();
		ui.tap(&Finder::aria_role(Role::Button, l.editor_daily()))
			.unwrap();
		ui.enter_text(&input(l.editor_reward_amount_label()), "1.25")
			.unwrap();
		for label in [
			l.editor_prompt_label(),
			l.editor_title_label(),
			l.editor_description_label(),
			l.editor_place_pin(),
			l.editor_latitude_label(),
			l.editor_longitude_label(),
			l.editor_proof_title_label(),
			l.editor_proof_instructions_label(),
			l.editor_verifier_prompt_label(),
			l.editor_time_zone_label(),
			l.editor_opens_label(),
			l.editor_closes_label(),
			l.editor_max_completions_label(),
			l.editor_reward_amount_label(),
			l.editor_reward_max_payouts_label(),
			l.editor_reward_max_wins_label(),
			l.editor_reward_ends_label(),
			l.editor_reward_refund_semantic(),
		] {
			// The optional prompt also has a starter button with the same name.
			let labels = ui.find_all(&Finder::text(label));
			assert_eq!(
				labels.len(),
				if label == l.editor_prompt_label() {
					2
				} else {
					1
				},
				"{label}"
			);
			let text = labels.last().unwrap().frame;
			let field = ui.find(&input(label)).unwrap().frame;
			assert!(text.x >= 0.0 && text.x + text.width <= 320.0, "{label}");
			assert!(text.y + text.height <= field.y, "{label}");
		}
	}
}
