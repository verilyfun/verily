//! Editing state by proof kind. Unchecking a proof leaves its unfinished text
//! in the form, but only selected proofs are sent to the server.
mod labels;

pub(crate) use labels::movement_name;
pub(crate) use labels::quick_name;

use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;

use super::problems::{Issue, Length, Part, Problem, Problems, Spot, passed};
use crate::chrome;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::model::CameraMovement;
use crate::model::ConfirmationMode;
use crate::model::ProofCheck;
use crate::model::ProofKind;
use crate::model::ProofRule;
use crate::model::QuickCheck;
use crate::model::QuickTask;
use crate::model::VerilyAppRow;
use crate::ops::ListMyApps;
use crate::routes::Navigation;
use crate::routes::Route;
use crate::state::use_visit_query;
use crate::theme;

#[derive(Clone, Copy)]
pub(super) struct Forms {
	state: RwSignal<Vec<Form>>,
	l10n: L10n,
}

#[derive(Clone, PartialEq)]
pub(super) struct Form {
	rule: ProofRule,
	// Preserve incomplete numeric input until save, including an empty field.
	shortest: String,
	longest: String,
	count: String,
	search: String,
	show_all: bool,
	legacy_manual: bool,
}

impl Form {
	fn new(rule: ProofRule, existing: bool) -> Self {
		let recording = rule.recording.unwrap_or_default();
		let count = match &rule.check {
			ProofCheck::Repetitions { repetitions, .. } => *repetitions,
			_ => 10,
		};
		let legacy_manual = existing
			&& matches!(&rule.check,
			ProofCheck::Media { prompt, local_check: None } if prompt.is_empty());
		Self {
			rule,
			shortest: recording.min_seconds.to_string(),
			longest: recording.max_seconds.to_string(),
			count: count.to_string(),
			search: String::new(),
			show_all: false,
			legacy_manual,
		}
	}

	fn finish(mut self) -> Result<ProofRule, Vec<Problem>> {
		let kind = self.rule.kind;
		let spot = |part| Spot::Proof(kind, part);
		let rule = &mut self.rule;
		let mut found = Vec::new();
		found.extend(Length::NAME.check(spot(Part::Name), &rule.title));
		found.extend(Length::INSTRUCTIONS.check(spot(Part::Instructions), &rule.instructions));
		if let Some(recording) = &mut rule.recording {
			let mut seconds = |part, text: &str, least| {
				let seconds = text
					.trim()
					.parse()
					.ok()
					.filter(|seconds| (least..=300).contains(seconds));
				if seconds.is_none() {
					found.push(Problem::new(spot(part), Issue::Seconds));
				}
				seconds
			};
			let shortest = seconds(Part::Shortest, &self.shortest, 3);
			recording.min_seconds = shortest.unwrap_or(3);
			// A longest under the shortest is the longest's to fix.
			recording.max_seconds =
				seconds(Part::Longest, &self.longest, recording.min_seconds).unwrap_or(300);
		}
		match &mut rule.check {
			ProofCheck::Partner { app_id, .. } if app_id.is_empty() => {
				found.push(Problem::new(spot(Part::App), Issue::App));
			}
			ProofCheck::Media {
				prompt,
				local_check,
			} => {
				let length = prompt.trim().chars().count();
				if !(10..=2000).contains(&length)
					&& !(length == 0 && (self.legacy_manual || local_check.is_some()))
				{
					found.push(Problem::new(spot(Part::Check), Issue::Check));
				}
			}
			ProofCheck::Repetitions {
				movement,
				repetitions,
			} => {
				let most = rule.recording.map_or(u32::MAX, |recording| {
					movement.most_in(recording.max_seconds)
				});
				match self.count.trim().parse() {
					Ok(count) if (1..=most.min(1000)).contains(&count) => *repetitions = count,
					Ok(count) if (1..=1000).contains(&count) => {
						found.push(Problem::new(spot(Part::Reps), Issue::RepsWontFit { most }));
					}
					_ => found.push(Problem::new(spot(Part::Reps), Issue::Reps)),
				}
			}
			_ => {}
		}
		if found.is_empty() {
			Ok(self.rule)
		} else {
			Err(found)
		}
	}
}

impl Forms {
	pub(super) fn remember(key: &str) -> Self {
		Self {
			state: crate::state::remember(&format!("{key}.proof_rules"), Vec::new),
			l10n: use_l10n(),
		}
	}

	pub(super) fn load(self, rules: Vec<ProofRule>, existing: bool) {
		self.state.set(
			rules
				.into_iter()
				.map(|rule| Form::new(rule, existing))
				.collect(),
		);
	}

	/// What isn't as a new action has it, in any proof, selected or not.
	pub(super) fn written(self) -> Vec<Form> {
		let mut forms = self.state.get();
		forms.retain(|form| *form != Form::new(blank(form.rule.kind, self.l10n), false));
		forms
	}

	fn get(self, kind: ProofKind) -> Form {
		self.state
			.get()
			.into_iter()
			.find(|form| form.rule.kind == kind)
			.unwrap_or_else(|| Form::new(blank(kind, self.l10n), false))
	}

	/// Every selected proof's rule, or everything wrong with any of them.
	pub(super) fn finish(self, proofs: &[ProofKind]) -> Result<Vec<ProofRule>, Vec<Problem>> {
		let mut found = Vec::new();
		let rules = proofs
			.iter()
			.filter_map(|&kind| passed(self.get(kind).finish(), &mut found))
			.collect();
		if found.is_empty() {
			Ok(rules)
		} else {
			Err(found)
		}
	}

	pub(super) fn fields(
		self,
		kind: ProofKind,
		problems: Problems,
		navigation: &Navigation,
	) -> Element {
		let l = use_l10n();
		let edit = Edit {
			forms: self,
			kind,
			problems,
		};
		let form = self.get(kind);
		let rule = &form.rule;
		let mut panel = View()
			.class(theme::STACK)
			.child(chrome::Title(heading(kind, &l)))
			.children(help(rule, &l).map(chrome::Muted))
			.child(edit.field(Part::Name, &rule.title, |f| Some(&mut f.rule.title)))
			.child(edit.field(Part::Instructions, &rule.instructions, |f| {
				Some(&mut f.rule.instructions)
			}));
		if let Some(recording) = rule.recording {
			panel = panel
				.child(edit.field(Part::Shortest, &form.shortest, |f| Some(&mut f.shortest)))
				.child(edit.field(Part::Longest, &form.longest, |f| Some(&mut f.longest)))
				.child(
					edit.choice(l.editor_spoken_challenge(), recording.spoken_word, |f| {
						if let Some(rule) = &mut f.rule.recording {
							rule.spoken_word = !rule.spoken_word;
						}
					}),
				)
				.child(chrome::Muted(l.editor_spoken_challenge_help()));
		}
		match &rule.check {
			ProofCheck::Standard {} => panel,
			ProofCheck::Partner { app_id, mode } => panel.child(problems.choices(
				Spot::Proof(kind, Part::App),
				edit.partner(app_id, *mode, navigation),
			)),
			ProofCheck::Repetitions { movement, .. } => {
				panel.child(edit.reps(*movement, &form.count))
			}
			ProofCheck::Media {
				prompt,
				local_check,
			} => {
				// A rep target takes the place of creator criteria. Never erase a
				// written check when switching modes.
				if kind == ProofKind::Video && prompt.is_empty() && local_check.is_none() {
					panel = panel.child(edit.choice(l.editor_kind_movement_reps(), false, |f| {
						f.rule.check = ProofCheck::Repetitions {
							movement: CameraMovement::Squats,
							repetitions: 10,
						};
					}));
				}
				panel
					.child(edit.field(Part::Check, prompt, |f| {
						let ProofCheck::Media { prompt, .. } = &mut f.rule.check else {
							return None;
						};
						Some(prompt)
					}))
					.child(chrome::Muted(if local_check.is_some() {
						l.editor_quick_check_prompt_help()
					} else if form.legacy_manual {
						l.editor_manual_check_help()
					} else {
						l.editor_verifier_prompt_help()
					}))
					.child(edit.quick(local_check.as_ref(), &form))
			}
		}
	}
}

/// Apps are registered on a page of their own. What's typed here is still here
/// when its creator comes back.
fn no_apps(navigation: Navigation) -> Element {
	let l = use_l10n();
	View()
		.class(theme::STACK)
		.role(Role::Group)
		.aria_label(l.editor_app_picker_label())
		.child(chrome::Muted(l.editor_app_none()))
		.child(View().class(theme::ROW).child(chrome::Quiet(
			l.hub_apps_open(),
			move || navigation.navigate(Route::Apps),
			false,
			251,
		)))
}

/// The heading of a proof's part of the form.
pub(super) fn heading(kind: ProofKind, l: &L10n) -> &'static str {
	match kind {
		ProofKind::Photo => l.editor_kind_photo(),
		ProofKind::Audio => l.editor_kind_audio(),
		ProofKind::Video => l.editor_kind_video(),
		ProofKind::Presence => l.editor_kind_location(),
		ProofKind::Movement => l.editor_kind_motion(),
		ProofKind::VenueCode => l.editor_kind_venue_code(),
		ProofKind::App => l.editor_kind_app(),
		ProofKind::Note => l.review_kind_note(),
	}
}

/// What people do for `rule`, and what that shows. A video that counts reps is
/// checked for something else than one that only has to show something. Nobody can
/// choose a note, so it has nothing to say here.
fn help(rule: &ProofRule, l: &L10n) -> Option<&'static str> {
	Some(match rule.kind {
		ProofKind::Photo => l.editor_kind_photo_help(),
		ProofKind::Audio => l.editor_kind_audio_help(),
		ProofKind::Video if matches!(rule.check, ProofCheck::Repetitions { .. }) => {
			l.editor_kind_movement_reps_help()
		}
		ProofKind::Video => l.editor_kind_video_help(),
		ProofKind::Presence => l.editor_kind_location_help(),
		ProofKind::Movement => l.editor_kind_motion_help(),
		ProofKind::VenueCode => l.editor_kind_venue_code_help(),
		ProofKind::App => l.editor_kind_app_help(),
		ProofKind::Note => return None,
	})
}

fn blank(kind: ProofKind, l: L10n) -> ProofRule {
	let (title, instructions) = match kind {
		ProofKind::Photo => (
			l.editor_kind_photo_default_title(),
			l.editor_kind_photo_default_instructions(),
		),
		ProofKind::Video => (
			l.editor_kind_video_default_title(),
			l.editor_kind_video_default_instructions(),
		),
		ProofKind::Audio => (
			l.editor_kind_audio_default_title(),
			l.editor_kind_audio_default_instructions(),
		),
		ProofKind::Movement => (
			l.editor_kind_motion_default_title(),
			l.editor_kind_motion_default_instructions(),
		),
		ProofKind::Presence => (
			l.editor_kind_location_default_title(),
			l.editor_kind_location_default_instructions(),
		),
		ProofKind::VenueCode => (
			l.editor_kind_venue_code_default_title(),
			l.editor_kind_venue_code_default_instructions(),
		),
		ProofKind::App => (
			l.editor_kind_app_default_title(),
			l.editor_kind_app_default_instructions(),
		),
		ProofKind::Note => ("", ""),
	};
	ProofRule::new(kind, title, instructions)
}

#[derive(Clone, Copy)]
struct Edit {
	forms: Forms,
	kind: ProofKind,
	problems: Problems,
}

impl Edit {
	fn update(self, change: impl FnOnce(&mut Form)) {
		let mut forms = self.forms.state.get();
		if let Some(form) = forms.iter_mut().find(|form| form.rule.kind == self.kind) {
			change(form);
		} else {
			let mut form = Form::new(blank(self.kind, self.forms.l10n), false);
			change(&mut form);
			forms.push(form);
		}
		self.forms.state.set(forms);
		// The server doesn't say which part of a proof it refused.
		self.problems.clear(Spot::Proofs);
	}

	fn field(self, part: Part, text: &str, value: fn(&mut Form) -> Option<&mut String>) -> Element {
		let spot = Spot::Proof(self.kind, part);
		let on_change = move |next: &str| {
			self.update(|form| {
				if let Some(field) = value(form) {
					next.clone_into(field);
				}
			});
		};
		// These hold whole sentences.
		if matches!(part, Part::Instructions | Part::Check) {
			self.problems.text_area(spot, text.to_owned(), on_change)
		} else {
			self.problems.field(spot, text, false, on_change)
		}
	}

	fn choice(
		self,
		label: &'static str,
		selected: bool,
		change: impl Fn(&mut Form) + Send + Sync + 'static,
	) -> Element {
		chrome::Choice::builder()
			.label(label)
			.selected(selected)
			.seed(chrome::seed_for(label))
			.on_press(move || self.update(&change))
			.build()
	}

	fn reps(self, current: CameraMovement, count: &str) -> Element {
		use CameraMovement::*;
		let l = use_l10n();
		let choices = [
			Squats,
			PressUps,
			SitUps,
			Lunges,
			StarJumps,
			Burpees,
			HighKnees,
			LateralRaises,
			BicepsCurls,
			SideBends,
			FootballKickUps,
			TableTennisBounces,
		]
		.into_iter()
		.map(|movement| {
			let label = labels::movement_name(movement);
			self.choice(label, movement == current, move |f| {
				if let ProofCheck::Repetitions {
					movement: exercise, ..
				} = &mut f.rule.check
				{
					*exercise = movement;
				}
			})
		})
		.collect::<Vec<_>>();
		View()
			.class(theme::STACK)
			.child(chrome::Body(l.editor_movement_label()))
			.child(View().class(theme::ROW).children(choices))
			.child(self.field(Part::Reps, count, |f| Some(&mut f.count)))
			.child(self.choice(l.editor_remove_target(), false, |f| {
				f.rule.check = ProofCheck::Media {
					prompt: String::new(),
					local_check: None,
				};
			}))
	}

	fn partner(self, selected: &str, mode: ConfirmationMode, navigation: &Navigation) -> Element {
		let l = use_l10n();
		let spot = Spot::Proof(self.kind, Part::App);
		let apps = use_visit_query(ListMyApps {});
		if apps.is_error() {
			return chrome::Muted(l.editor_apps_failed());
		}
		let Some(apps) = apps.data() else {
			return chrome::Loading(l.editor_apps_loading());
		};
		let active: Vec<_> = apps.iter().filter(|app| app.active).collect();
		if active.is_empty() {
			return no_apps(navigation.clone());
		}
		// The words that a new proof starts with name its App. The creator's own stay.
		let named = |app: &VerilyAppRow| {
			(
				l.editor_kind_app_named_title(&app.name),
				l.editor_kind_app_named_instructions(&app.name),
			)
		};
		let (mut titles, mut instructions): (Vec<_>, Vec<_>) = apps.iter().map(named).unzip();
		titles.push(l.editor_kind_app_default_title().to_owned());
		instructions.push(l.editor_kind_app_default_instructions().to_owned());
		let choices = active
			.iter()
			.map(|app| {
				let (id, (title, todo)) = (app.id.clone(), named(app));
				let (titles, instructions) = (titles.clone(), instructions.clone());
				chrome::Choice::builder()
					.label(app.name.clone())
					.selected(app.id == selected)
					.seed(chrome::seed_for(&id))
					.on_press(move || {
						self.problems.clear(spot);
						self.update(|f| {
							let renamed = is_ready_made(&f.rule, &l);
							if renamed || titles.contains(&f.rule.title) {
								f.rule.title.clone_from(&title);
							}
							if renamed || instructions.contains(&f.rule.instructions) {
								f.rule.instructions.clone_from(&todo);
							}
							if let ProofCheck::Partner { app_id, .. } = &mut f.rule.check {
								app_id.clone_from(&id);
							}
						})
					})
					.build()
			})
			.collect::<Vec<_>>();
		let picker = View()
			.class(theme::STACK)
			.role(Role::Group)
			.aria_label(l.editor_app_picker_label())
			.child(chrome::Body(l.editor_app_picker_label()))
			.child(View().class(theme::ROW).children(choices));
		let Some(app) = active.iter().find(|app| app.id == selected) else {
			let hint = self.problems.at(spot).is_none();
			return picker.children(hint.then(|| chrome::Muted(l.editor_app_missing())));
		};
		let modes = [
			(ConfirmationMode::Push, l.editor_app_mode_push()),
			(ConfirmationMode::Pull, l.editor_app_mode_pull()),
		]
		.into_iter()
		.map(|(value, label)| {
			self.choice(label, value == mode, move |f| {
				self.problems.clear(spot);
				if let ProofCheck::Partner { mode, .. } = &mut f.rule.check {
					*mode = value;
				}
			})
		})
		.collect::<Vec<_>>();
		picker
			.child(chrome::Body(l.editor_app_mode_label(&app.name)))
			.child(View().class(theme::ROW).children(modes))
			.child(chrome::Muted(match mode {
				ConfirmationMode::Push => l.editor_app_mode_push_body(&app.name),
				ConfirmationMode::Pull if app.webhook_url.is_none() => {
					l.editor_app_mode_pull_needs_webhook(&app.name)
				}
				ConfirmationMode::Pull => l.editor_app_mode_pull_body(&app.name),
			}))
	}

	fn quick(self, current: Option<&QuickCheck>, form: &Form) -> Element {
		let l = use_l10n();
		let tasks = [
			(
				QuickTask::Gesture,
				l.editor_quick_check_task_gesture(),
				"Thumb_Up",
			),
			(
				QuickTask::Object,
				l.editor_quick_check_task_object(),
				"bicycle",
			),
			(
				QuickTask::Sound,
				l.editor_quick_check_task_sound(),
				"Clapping",
			),
		]
		.into_iter()
		.filter(|(task, ..)| (*task == QuickTask::Sound) == (self.kind == ProofKind::Audio))
		.map(|(task, label, default)| {
			self.choice(label, current.is_some_and(|c| c.task == task), move |f| {
				let ProofCheck::Media { local_check, .. } = &mut f.rule.check else {
					return;
				};
				if local_check.as_ref().is_some_and(|c| c.task == task) {
					return;
				}
				f.search.clear();
				f.show_all = false;
				let previous = local_check.as_ref();
				*local_check = Some(QuickCheck {
					task,
					label: default.to_owned(),
					min_score: previous.map_or(0.6, |c| c.min_score),
					min_frames: previous
						.map_or(if self.kind == ProofKind::Photo { 1 } else { 3 }, |c| {
							c.min_frames
						}),
				});
			})
		})
		.collect::<Vec<_>>();
		let panel = View()
			.class(theme::STACK)
			.child(chrome::Body(l.editor_quick_check_title()))
			.child(View().class(theme::ROW).children(tasks));
		let Some(check) = current else {
			return panel;
		};
		let search_text = form.search.trim().to_lowercase();
		let mut labels = labels::options(check.task);
		let mut panel = panel.child(chrome::Muted(l.editor_quick_check_seen()));
		if form.rule.recording.is_some_and(|rule| rule.spoken_word) {
			panel = panel.child(chrome::Muted(l.editor_quick_check_spoken_help()));
		}
		if labels.len() > 8 {
			panel = panel.child(
				chrome::Field::builder()
					.label(l.editor_quick_check_search())
					.value(form.search.as_str())
					.on_change(move |next| self.update(|f| next.clone_into(&mut f.search)))
					.build(),
			);
		}
		labels.retain(|(_, label)| label.to_lowercase().contains(&search_text));
		let truncated = !form.show_all && labels.len() > 8;
		if truncated {
			labels.sort_by_key(|(id, _)| *id != check.label);
			labels.truncate(8);
		}
		if labels.is_empty() {
			panel = panel.child(chrome::Muted(l.editor_quick_check_no_matches()));
		}
		let choices = labels
			.into_iter()
			.map(|(id, label)| {
				self.choice(label, check.label == id, move |f| {
					if let Some(quick) = f.quick_mut() {
						id.clone_into(&mut quick.label);
					}
					f.search.clear();
					f.show_all = false;
				})
			})
			.collect::<Vec<_>>();
		panel = panel.child(View().class(theme::ROW).children(choices));
		if truncated {
			panel =
				panel.child(self.choice(l.editor_quick_show_all(), false, |f| f.show_all = true));
		}
		if self.kind != ProofKind::Photo {
			let adjust = |step: i64, label: &'static str| {
				let next = check.min_frames.saturating_add(step);
				chrome::Quiet::builder()
					.label(label)
					.disabled(!(1..=30).contains(&next))
					.on_press(move || {
						self.update(|f| {
							if let Some(quick) = f.quick_mut() {
								quick.min_frames = next;
							}
						})
					})
					.seed(chrome::seed_for(label))
					.build()
			};
			panel = panel
				.child(chrome::Body(l.editor_quick_check_frames(check.min_frames)))
				.child(
					View()
						.class(theme::ROW)
						.child(adjust(-1, l.editor_motion_fewer()))
						.child(adjust(1, l.editor_motion_more())),
				)
				.child(chrome::Muted(l.editor_quick_check_frames_help()));
		}
		let levels = [
			(0.6, l.editor_quick_standard()),
			(0.8, l.editor_quick_strict()),
		]
		.into_iter()
		.map(|(score, label)| {
			self.choice(
				label,
				(check.min_score - score).abs() < f64::EPSILON,
				move |f| {
					if let Some(quick) = f.quick_mut() {
						quick.min_score = score;
					}
				},
			)
		})
		.collect::<Vec<_>>();
		panel
			.child(View().class(theme::ROW).children(levels))
			.child(self.choice(l.editor_quick_check_remove(), false, |f| {
				if let ProofCheck::Media { local_check, .. } = &mut f.rule.check {
					*local_check = None;
				}
			}))
	}
}

impl Form {
	fn quick_mut(&mut self) -> Option<&mut QuickCheck> {
		match &mut self.rule.check {
			ProofCheck::Media { local_check, .. } => local_check.as_mut(),
			_ => None,
		}
	}
}

/// Whether `rule` still says what a new App proof starts with, for whichever App.
/// The App can have been renamed since, and then only these words know the name it
/// had. Both have to name the same one, so that no words of the creator's count.
fn is_ready_made(rule: &ProofRule, l10n: &L10n) -> bool {
	const NAME: &str = "\u{0}";
	let title = l10n.editor_kind_app_named_title(NAME);
	title
		.split_once(NAME)
		.and_then(|(before, after)| rule.title.strip_prefix(before)?.strip_suffix(after))
		.is_some_and(|name| rule.instructions == l10n.editor_kind_app_named_instructions(name))
}

#[cfg(test)]
mod tests {
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::Route;
	use crate::editor::problems::tests::river_club;
	use crate::editor::replace::tests::{enter, tick};
	use crate::editor::status::tests::{Screen, action};
	use crate::model::{DraftInput, DraftStatus};
	use crate::partner_test::button;
	use crate::partner_test::tester_with_height;
	use crate::state::query_scope;

	const NAME: &str = "What to call it";
	const TODO: &str = "What people do for it";
	const RIVER: &str = "River Club";
	const LAKE: &str = "Lake Club";
	const THE_APP: &str = "Do it in the App. It confirms with Verily for you.";
	const THE_RIVER: &str = "Do it in River Club. It confirms with Verily for you.";
	const THE_LAKE: &str = "Do it in Lake Club. It confirms with Verily for you.";

	/// What the form says about its only proof.
	fn text(screen: &Screen, field: &str) -> String {
		let field = Finder::aria_role(Role::TextBox, field);
		let field = screen.ui.find(&field).unwrap();
		field.props.value.clone().unwrap_or_default()
	}

	fn todo(screen: &Screen) -> String {
		text(screen, TODO)
	}

	/// Gives the creator two Apps. Verily can only ask the second one.
	fn with_apps(mut screen: Screen) -> Screen {
		let lake = VerilyAppRow {
			id: "lake".into(),
			name: LAKE.into(),
			webhook_url: Some("https://lake.example.com/verily".into()),
			..river_club()
		};
		lists(&mut screen, vec![river_club(), lake]);
		screen
	}

	/// The server lists these `apps` as the creator's.
	fn lists(screen: &mut Screen, apps: Vec<VerilyAppRow>) {
		screen.owner.with(|| {
			use_query_client().set_query_data(
				&query_scope::<ListMyApps>(),
				ListMyApps {}.into(),
				apps,
			);
		});
		screen.ui.pump();
	}

	fn confirmed_by_an_app() -> Screen {
		let mut screen = with_apps(Screen::open(Route::NewAction));
		tick(&mut screen, "Photo");
		tick(&mut screen, "App confirms");
		screen
	}

	/// The App they register there is listed when they come back, beside all that
	/// they had written.
	#[test]
	fn a_creator_without_an_app_can_go_and_register_one() {
		const NONE: &str = "You have no active Apps yet. Create one first.";
		const APPS: &str = "Manage Apps";
		let mut screen = Screen::open(Route::NewAction);
		tick(&mut screen, "Photo");
		tick(&mut screen, "App confirms");
		let revoked = VerilyAppRow {
			active: false,
			..river_club()
		};
		lists(&mut screen, vec![revoked.clone()]);
		assert_eq!(screen.shows(NONE), 1);
		screen.type_title("Join a guided walk");
		enter(&mut screen, TODO, "Come on the walk.");

		screen.press(APPS);
		assert_eq!(screen.navigation.current(), Route::Apps);
		let lake = VerilyAppRow {
			id: "lake".into(),
			name: LAKE.into(),
			..river_club()
		};
		lists(&mut screen, vec![revoked, lake]);
		screen.back();
		assert_eq!(screen.navigation.current(), Route::NewAction);
		assert_eq!(screen.shows(NONE), 0);
		assert_eq!(screen.buttons(&[APPS, LAKE, RIVER]), [0, 1, 0]);
		assert_eq!(screen.title(), "Join a guided walk");
		assert_eq!(todo(&screen), "Come on the walk.");
	}

	/// People read this before they start, and nothing else names the App there.
	#[test]
	fn what_people_do_names_the_app_until_the_creator_writes_it() {
		let mut screen = confirmed_by_an_app();
		assert_eq!(text(&screen, NAME), "Confirmed by your App");
		assert_eq!(todo(&screen), THE_APP);
		screen.press(RIVER);
		assert_eq!(text(&screen, NAME), "Confirmed by River Club");
		assert_eq!(todo(&screen), THE_RIVER);
		// Each keeps what the creator wrote, whatever becomes of the other.
		enter(&mut screen, NAME, "Join the walk");
		screen.press(LAKE);
		assert_eq!(text(&screen, NAME), "Join the walk");
		assert_eq!(todo(&screen), THE_LAKE);
		for written in ["Come on the walk.", ""] {
			enter(&mut screen, TODO, written);
			for app in [RIVER, LAKE] {
				screen.press(app);
				assert_eq!(todo(&screen), written);
			}
		}
	}

	#[test]
	fn a_stored_draft_keeps_what_people_do_until_its_creator_picks_another_app() {
		let mut rule = ProofRule::new(ProofKind::App, "Join the walk", THE_APP);
		rule.check = ProofCheck::Partner {
			app_id: river_club().id,
			mode: ConfirmationMode::Push,
		};
		let mut screen = with_apps(Screen::editing(DraftInput {
			proofs: vec![ProofKind::App],
			proof_rules: vec![rule],
			..action(DraftStatus::Draft)
		}));
		assert_eq!(todo(&screen), THE_APP);
		screen.press(LAKE);
		assert_eq!(todo(&screen), THE_LAKE);
	}

	/// The draft still names the App as it was called when it was saved, and people
	/// would read that somebody else's App confirms it.
	#[test]
	fn the_name_of_a_renamed_app_goes_with_the_app() {
		const OLD_NAME: &str = "Confirmed by Brook Club";
		const OLD_TODO: &str = "Do it in Brook Club. It confirms with Verily for you.";
		let new = ("Confirmed by Lake Club", THE_LAKE);
		for (title, instructions, says) in [
			(OLD_NAME, OLD_TODO, new),
			// These are the creator's own words, or they can be.
			(
				OLD_NAME,
				"Come on the walk.",
				(OLD_NAME, "Come on the walk."),
			),
			("Join the walk", OLD_TODO, ("Join the walk", OLD_TODO)),
			(
				"Confirmed by the guide",
				OLD_TODO,
				("Confirmed by the guide", OLD_TODO),
			),
		] {
			let mut rule = ProofRule::new(ProofKind::App, title, instructions);
			rule.check = ProofCheck::Partner {
				app_id: river_club().id,
				mode: ConfirmationMode::Push,
			};
			let mut screen = with_apps(Screen::editing(DraftInput {
				proofs: vec![ProofKind::App],
				proof_rules: vec![rule],
				..action(DraftStatus::Draft)
			}));
			assert_eq!(text(&screen, NAME), title);
			screen.press(LAKE);
			let now = (text(&screen, NAME), todo(&screen));
			assert_eq!((now.0.as_str(), now.1.as_str()), says, "{title}");
		}
	}

	/// The App can't confirm anything from before somebody linked it and
	/// started.
	#[test]
	fn how_an_app_confirms_says_what_people_do_first() {
		let push = |name: &str| {
			format!(
				"People link {name} and press “Start” in Verily first. {name}'s server can only \
				 confirm what they do after that."
			)
		};
		let mut screen = confirmed_by_an_app();
		for name in [RIVER, LAKE] {
			screen.press(name);
			assert_eq!(screen.shows(&push(name)), 1, "{name}");
		}
		screen.press("Verily asks it");
		assert_eq!(screen.shows(&push(LAKE)), 0);
		assert_eq!(
			screen.shows(
				"Once people have linked Lake Club and pressed “Start”, they tap “I did it”, and \
				 Verily asks Lake Club's webhook straight away. They can add a username or order \
				 number so Lake Club can find them."
			),
			1
		);
	}

	#[test]
	fn a_venue_code_says_that_its_creator_shows_it() {
		const HELP: &str = "You show a code on a screen at the venue, and it changes every few \
		                    minutes. Get it with “Show venue code” once you've saved the draft.";
		let mut screen = Screen::open(Route::NewAction);
		assert_eq!(screen.shows(HELP), 0);
		tick(&mut screen, "Venue code");
		assert_eq!(screen.shows(HELP), 1);
	}

	/// Each says its own, right under its heading, and only while it's chosen.
	#[test]
	fn a_chosen_proof_says_what_people_do_and_what_that_shows() {
		let l = L10n::new(&[]);
		let kinds = [
			(
				l.do_proof_photo(),
				ProofKind::Photo,
				l.editor_kind_photo_help(),
			),
			(
				l.do_proof_video(),
				ProofKind::Video,
				l.editor_kind_video_help(),
			),
			(
				l.do_proof_audio(),
				ProofKind::Audio,
				l.editor_kind_audio_help(),
			),
			(
				l.do_proof_place(),
				ProofKind::Presence,
				l.editor_kind_location_help(),
			),
			(
				l.do_proof_motion(),
				ProofKind::Movement,
				l.editor_kind_motion_help(),
			),
			(
				l.do_proof_venue_code(),
				ProofKind::VenueCode,
				l.editor_kind_venue_code_help(),
			),
			(l.do_proof_app(), ProofKind::App, l.editor_kind_app_help()),
		];
		let mut screen = Screen::open(Route::NewAction);
		// A new action starts with a photo.
		tick(&mut screen, l.do_proof_photo());
		for (choice, chosen, help) in kinds {
			tick(&mut screen, choice);
			for (_, kind, text) in kinds {
				assert_eq!(
					screen.shows(text),
					usize::from(kind == chosen),
					"{choice}: {text}"
				);
			}
			let top = |text| screen.ui.find(&Finder::text(text)).unwrap().frame.y;
			let name = Finder::aria_role(Role::TextBox, NAME);
			let name = screen.ui.find(&name).unwrap().frame.y;
			assert!(
				top(heading(chosen, &l)) < top(help) && top(help) < name,
				"{choice}"
			);
			tick(&mut screen, choice);
			assert_eq!(screen.shows(help), 0, "{choice}");
		}
	}

	/// It's on for every new recording, and nobody can tell from its name why.
	#[test]
	fn a_recording_says_what_its_spoken_word_is_for() {
		let l = L10n::new(&[]);
		let mut screen = Screen::open(Route::NewAction);
		assert_eq!(screen.shows(l.editor_spoken_challenge_help()), 0);
		tick(&mut screen, l.do_proof_audio());
		for _ in 0..2 {
			assert_eq!(screen.shows(l.editor_spoken_challenge_help()), 1);
			screen.press(l.editor_spoken_challenge());
		}
	}

	#[test]
	fn a_video_that_counts_reps_says_so_in_place_of_what_a_video_says() {
		let l = L10n::new(&[]);
		let helps = [
			l.editor_kind_video_help(),
			l.editor_kind_movement_reps_help(),
		];
		let says = |screen: &Screen| helps.map(|text| screen.shows(text));
		let mut screen = Screen::open(Route::NewAction);
		tick(&mut screen, l.do_proof_video());
		assert_eq!(says(&screen), [1, 0]);
		for _ in 0..2 {
			screen.press(l.editor_kind_movement_reps());
			assert_eq!(says(&screen), [0, 1]);
			screen.press(l.editor_remove_target());
			assert_eq!(says(&screen), [1, 0]);
		}
	}

	#[test]
	fn a_creator_reads_that_people_see_what_a_quick_check_looks_for() {
		let mut ui = tester_with_height(
			|| {
				Forms::remember("seen").fields(
					ProofKind::Photo,
					Problems::new("seen"),
					&Navigation::new(Route::NewAction),
				)
			},
			4000.0,
		);
		let l = L10n::new(&[]);
		let seen = Finder::text(l.editor_quick_check_seen());
		assert!(ui.find(&seen).is_err(), "nothing is checked for yet");
		ui.tap(&button(l.editor_quick_check_task_gesture()))
			.unwrap();
		assert_eq!(ui.find_all(&seen).len(), 1, "{}", ui.tree());
	}

	#[test]
	fn edits_are_keyed_by_kind_and_incomplete_numbers_do_not_overwrite_targets() {
		Owner::new().with(|| {
			L10n::new(&[]).provide();
			let forms = Forms::remember("test");
			let mut video = blank(ProofKind::Video, forms.l10n);
			video.check = ProofCheck::Repetitions {
				movement: CameraMovement::TableTennisBounces,
				repetitions: 20,
			};
			let mut photo = blank(ProofKind::Photo, forms.l10n);
			photo.check = ProofCheck::Media {
				prompt: "Show the goal posts.".into(),
				local_check: Some(QuickCheck {
					task: QuickTask::Object,
					label: "sports ball".into(),
					min_score: 0.74,
					min_frames: 1,
				}),
			};
			forms.load(vec![video.clone(), photo.clone()], true);
			let edit = Edit {
				forms,
				kind: ProofKind::Video,
				problems: Problems::new("test"),
			};
			let wrong = |kind, part, issue| Err(vec![Problem::new(Spot::Proof(kind, part), issue)]);
			edit.update(|form| form.count.clear());
			assert_eq!(
				forms.finish(&[ProofKind::Video]),
				wrong(ProofKind::Video, Part::Reps, Issue::Reps)
			);
			assert_eq!(
				forms.finish(&[ProofKind::Photo]).unwrap(),
				vec![photo.clone()]
			);
			edit.update(|form| form.count = "20".into());
			assert_eq!(
				forms.finish(&[ProofKind::Photo, ProofKind::Video]).unwrap(),
				vec![photo, video]
			);
			forms.load(vec![blank(ProofKind::App, forms.l10n)], false);
			assert_eq!(
				forms.finish(&[ProofKind::App]),
				wrong(ProofKind::App, Part::App, Issue::App)
			);
			assert_eq!(
				forms.finish(&[ProofKind::Video]),
				wrong(ProofKind::Video, Part::Check, Issue::Check)
			);
		});
	}

	#[test]
	fn a_proof_reports_everything_wrong_with_it_at_once() {
		Owner::new().with(|| {
			let mut rule = ProofRule::new(ProofKind::Video, "", "a".repeat(1001));
			rule.check = ProofCheck::Repetitions {
				movement: CameraMovement::Burpees,
				repetitions: 10,
			};
			let mut form = Form::new(rule, false);
			let found = |form: &Form| {
				form.clone()
					.finish()
					.err()
					.unwrap_or_default()
					.into_iter()
					.map(|problem| match problem.spot {
						Spot::Proof(ProofKind::Video, part) => (part, problem.issue),
						spot => panic!("{spot:?}"),
					})
					.collect::<Vec<_>>()
			};
			form.shortest = "2".into();
			form.longest = "301".into();
			form.count = "0".into();
			assert_eq!(
				found(&form),
				[
					(Part::Name, Issue::Empty),
					(Part::Instructions, Issue::TooLong { by: 1 }),
					(Part::Shortest, Issue::Seconds),
					(Part::Longest, Issue::Seconds),
					(Part::Reps, Issue::Reps),
				]
			);
			form.rule.title = "Ten burpees".into();
			form.rule.instructions = "Stay in frame.".into();
			form.shortest = "30".into();
			form.longest = "29".into();
			form.count = "1".into();
			assert_eq!(found(&form), [(Part::Longest, Issue::Seconds)]);
			// Ten burpees take 25 seconds at the very least.
			form.shortest = "3".into();
			form.longest = "24".into();
			form.count = "10".into();
			assert_eq!(found(&form), [(Part::Reps, Issue::RepsWontFit { most: 9 })]);
			form.longest = "25".into();
			assert_eq!(found(&form), []);
		});
	}
}
