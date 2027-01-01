//! Editing state by proof kind. Unchecking a proof leaves its unfinished text
//! in the form, but only selected proofs are sent to the server.
mod labels;

pub(crate) use labels::movement_name;
pub(crate) use labels::quick_name;

use leptoskit::native::FocusRequest;
use leptoskit::native::Role;
use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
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
use crate::state::remember;
use crate::state::use_visit_query;
use crate::theme;

#[derive(Clone, Copy)]
pub(super) struct Forms {
	state: RwSignal<Vec<Form>>,
	l10n: L10n,
	/// Each moves the focus within one proof's quick check: the photo's, the
	/// video's and the audio's.
	led: [FocusRequest; 3],
}

#[derive(Clone, PartialEq)]
pub(super) struct Form {
	rule: ProofRule,
	// Preserve incomplete numeric input until save, including an empty field.
	shortest: String,
	longest: String,
	count: String,
	/// What kind of thing a quick check is to look for, until one is picked.
	looking_for: Option<QuickTask>,
	search: String,
	show_all: bool,
	/// Whether the last change to this proof leads the focus to what took the place
	/// of the button that made it.
	leads: bool,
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
			looking_for: None,
			search: String::new(),
			show_all: false,
			leads: false,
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
			state: remember(&format!("{key}.proof_rules"), Vec::new),
			l10n: use_l10n(),
			led: remember(&format!("{key}.proof_rules.led"), || {
				[
					FocusRequest::new(),
					FocusRequest::new(),
					FocusRequest::new(),
				]
			})
			.get(),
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

	/// What isn't as a new action has it, in any proof, selected or not. Looking
	/// through what a quick check can find writes nothing.
	pub(super) fn written(self) -> Vec<Form> {
		let mut forms = self.state.get();
		for form in &mut forms {
			form.stop_looking();
			form.leads = false;
		}
		forms.retain(|form| *form != Form::new(blank(form.rule.kind, self.l10n), false));
		forms
	}

	/// For whoever chooses which proofs to ask for, and has the focus there. Nothing
	/// that was pressed in a proof before leads it away, now or once that's back.
	pub(super) fn stay(self) {
		let mut forms = self.state.get_untracked();
		if forms.iter().any(|form| form.leads) {
			for form in &mut forms {
				form.leads = false;
			}
			self.state.set(forms);
		}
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
					panel = panel.child(edit.choice(
						l.editor_kind_movement_reps(),
						false,
						Form::count_reps,
					));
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
		self.change(false, change);
	}

	/// Makes this change, which `leads` the focus or leaves it where it is. Returns
	/// whether it changed anything: a press can come after one that took its button
	/// away, and before that is drawn.
	fn change(self, leads: bool, change: impl FnOnce(&mut Form)) -> bool {
		let before = self.forms.written();
		let mut forms = self.forms.state.get();
		let at = forms.iter().position(|form| form.rule.kind == self.kind);
		let at = at.unwrap_or_else(|| {
			forms.push(Form::new(blank(self.kind, self.forms.l10n), false));
			forms.len() - 1
		});
		let form = &mut forms[at];
		let was = form.clone();
		change(form);
		let changed = *form != was;
		if changed {
			form.leads = leads;
		}
		self.forms.state.set(forms);
		if self.forms.written() != before {
			// The server doesn't say which part of a proof it refused.
			self.problems.clear(Spot::Proofs);
		}
		changed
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

	/// A [`choice`](Self::choice) that isn't there any more once it's pressed, or
	/// somewhere else. The focus goes to what has `led` by then.
	fn leading(
		self,
		led: FocusRequest,
		label: &'static str,
		selected: bool,
		change: impl Fn(&mut Form) + Send + Sync + 'static,
	) -> Element {
		chrome::Choice::builder()
			.label(label)
			.selected(selected)
			.seed(chrome::seed_for(label))
			.on_press(move || {
				if self.change(true, &change) {
					led.request();
				}
			})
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
		let hears = self.kind == ProofKind::Audio;
		let open = form.looks_for();
		let [photo, video, audio] = self.forms.led;
		let led = match self.kind {
			ProofKind::Photo => photo,
			ProofKind::Video => video,
			_ => audio,
		};
		let tasks = [
			(QuickTask::Gesture, l.editor_quick_check_task_gesture()),
			(QuickTask::Object, l.editor_quick_check_task_object()),
			(QuickTask::Sound, l.editor_quick_check_task_sound()),
		]
		.into_iter()
		.filter(|(task, _)| (*task == QuickTask::Sound) == hears)
		.enumerate()
		.map(|(place, (task, label))| {
			// Nobody has to show anything until its creator picks what.
			let choice = self.choice(label, open == Some(task), move |f| {
				if f.looks_for() != Some(task) {
					f.look_for(Some(task));
				}
			});
			if form.leads && open.is_none() && place == 0 {
				choice.focus_on(led)
			} else {
				choice
			}
		})
		.collect::<Vec<_>>();
		let panel = View()
			.class(theme::STACK)
			.child(chrome::Body(l.editor_quick_check_title()))
			.child(chrome::Muted(if hears {
				l.editor_quick_check_sound_help()
			} else {
				l.editor_quick_check_help()
			}))
			.child(View().class(theme::ROW).children(tasks));
		let Some(task) = open else {
			return panel;
		};
		let search_text = form.search.trim().to_lowercase();
		let mut labels = labels::options(task);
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
		let picked = current.map(|check| check.label.as_str());
		let truncated = !form.show_all && labels.len() > 8;
		let place = labels.iter().position(|(id, _)| Some(*id) == picked);
		// Where the one picked comes when it's too far down to be in the short list.
		let moved = place.filter(|place| *place >= 8);
		if truncated {
			// The others keep their places.
			if let Some(place) = moved {
				labels[..=place].rotate_right(1);
			}
			labels.truncate(8);
		}
		// The first that "Show all matches" adds: the short list had one less of these
		// when it began with the one picked.
		let added = if moved.is_some() { 7 } else { 8 };
		if labels.is_empty() {
			panel = panel.child(chrome::Muted(l.editor_quick_check_no_matches()));
		}
		let choices = (0..).zip(labels).map(|(place, (id, label))| {
			let picked = picked == Some(id);
			let choice = self.leading(led, label, picked, move |f| f.pick(task, id));
			let leads = if form.show_all {
				place == added
			} else {
				picked
			};
			if form.leads && leads {
				choice.focus_on(led)
			} else {
				choice
			}
		});
		let choices = choices.collect::<Vec<_>>();
		panel = panel.child(View().class(theme::ROW).children(choices));
		if truncated {
			let all = self.leading(led, l.editor_quick_show_all(), false, move |f| {
				// By then the list can be one of something else.
				f.show_all |= f.looks_for() == Some(task);
			});
			panel = panel.child(all);
		}
		let remove = self.leading(led, l.editor_quick_check_remove(), false, |f| {
			f.look_for(None)
		});
		let Some(check) = current else {
			return panel
				.child(chrome::Muted(l.editor_quick_check_none()))
				.child(remove);
		};
		if self.kind != ProofKind::Photo {
			let adjust = |step: i64, label: &'static str| {
				let next = check.min_frames.saturating_add(step);
				chrome::Quiet::builder()
					.label(label)
					.disabled(!(1..=30).contains(&next))
					.on_press(move || {
						self.update(|f| {
							if let Some(quick) = f.quick_mut() {
								let next = quick.min_frames.saturating_add(step);
								quick.min_frames = next.clamp(1, 30);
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
			.child(remove)
	}
}

impl Form {
	/// What kind of thing the quick check looks for, picked or not.
	fn looks_for(&self) -> Option<QuickTask> {
		match &self.rule.check {
			ProofCheck::Media {
				local_check: Some(check),
				..
			} => Some(check.task),
			_ => self.looking_for,
		}
	}

	/// Counts reps instead, as long as nothing else says what the video must show.
	fn count_reps(&mut self) {
		let is_free = matches!(&self.rule.check,
			ProofCheck::Media { prompt, local_check: None } if prompt.is_empty());
		if is_free {
			self.look_for(None);
			self.rule.check = ProofCheck::Repetitions {
				movement: CameraMovement::Squats,
				repetitions: 10,
			};
		}
	}

	/// Starts over with what a quick check is to look for, or takes it away. A video
	/// that counts reps has none.
	fn look_for(&mut self, task: Option<QuickTask>) {
		let ProofCheck::Media { local_check, .. } = &mut self.rule.check else {
			return;
		};
		*local_check = None;
		self.stop_looking();
		self.looking_for = task;
	}

	fn stop_looking(&mut self) {
		self.looking_for = None;
		self.search.clear();
		self.show_all = false;
	}

	/// Checks for `label`, and as strictly as for the one before it. A press can come
	/// after one that took the list away, and before that is drawn.
	fn pick(&mut self, task: QuickTask, label: &str) {
		if self.looks_for() != Some(task) {
			return;
		}
		let min_frames = if self.rule.kind == ProofKind::Photo {
			1
		} else {
			3
		};
		if let ProofCheck::Media { local_check, .. } = &mut self.rule.check {
			let before = local_check.take();
			*local_check = Some(QuickCheck {
				task,
				label: label.to_owned(),
				min_score: before.as_ref().map_or(0.6, |check| check.min_score),
				min_frames: before.map_or(min_frames, |check| check.min_frames),
			});
		}
		self.stop_looking();
	}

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
	use leptoskit::native::Tristate;
	use leptoskit::query::use_query_client;
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::Route;
	use crate::editor::problems::tests::{ready, river_club};
	use crate::editor::replace::tests::{enter, tick};
	use crate::editor::status::tests::{Screen, action, sent};
	use crate::follow::tests::Led;
	use crate::model::{DraftInput, DraftStatus};
	use crate::ops::SaveAction;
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

	/// Otherwise everybody would have to show whatever comes first in a list that
	/// its creator only looked at.
	#[test]
	fn a_quick_check_looks_for_nothing_until_its_creator_picks_something() {
		let l = L10n::new(&[]);
		let none = l.editor_quick_check_none();
		let remove = l.editor_quick_check_remove();
		let (gesture, thing) = (
			l.editor_quick_check_task_gesture(),
			l.editor_quick_check_task_object(),
		);
		let quick = |task, label: &str, min_frames| {
			Some(QuickCheck {
				task,
				label: label.into(),
				min_score: 0.6,
				min_frames,
			})
		};
		let thumb = || quick(QuickTask::Gesture, "Thumb_Up", 1);
		let clapping = || quick(QuickTask::Sound, "Clapping", 3);
		for (kind, presses, on, check) in [
			(ProofKind::Photo, vec![], vec![], None),
			(ProofKind::Photo, vec![gesture], vec![gesture], None),
			(ProofKind::Photo, vec![thing], vec![thing], None),
			(
				ProofKind::Photo,
				vec![gesture, "Thumbs up", gesture],
				vec![gesture, "Thumbs up", l.editor_quick_standard()],
				thumb(),
			),
			// Another kind of thing leaves nothing behind of the one before.
			(
				ProofKind::Photo,
				vec![gesture, "Thumbs up", thing],
				vec![thing],
				None,
			),
			(ProofKind::Photo, vec![thing, remove], vec![], None),
			(
				ProofKind::Photo,
				vec![gesture, "Thumbs up", remove],
				vec![],
				None,
			),
			(
				ProofKind::Audio,
				vec![l.editor_quick_check_task_sound()],
				vec![l.editor_quick_check_task_sound()],
				None,
			),
			(
				ProofKind::Audio,
				vec![l.editor_quick_check_task_sound(), "Clapping"],
				vec![
					l.editor_quick_check_task_sound(),
					"Clapping",
					l.editor_quick_standard(),
				],
				clapping(),
			),
		] {
			let case = format!("{kind:?} {presses:?}");
			let mut draft = ready();
			let mut rule = ProofRule::new(kind, "Show it", "Show it, close to the camera.");
			rule.check = draft.proof_rules[0].check.clone();
			draft.proofs = vec![kind];
			draft.proof_rules = vec![rule];
			let mut screen = Screen::editing(draft);
			let helps = [
				l.editor_quick_check_help(),
				l.editor_quick_check_sound_help(),
			];
			let hears = kind == ProofKind::Audio;
			for press in &presses {
				screen.press(press);
			}
			let says = helps.map(|help| screen.shows(help));
			assert_eq!(says, [usize::from(!hears), usize::from(hears)], "{case}");
			let pressed = |name: &&str| {
				let choice = screen.ui.find(&button(name)).unwrap();
				choice.props.aria().pressed == Some(Tristate::True)
			};
			let offered = [
				gesture,
				thing,
				l.editor_quick_check_task_sound(),
				"Thumbs up",
				"Bicycle",
				"Clapping",
				l.editor_quick_standard(),
			];
			let shown = offered
				.into_iter()
				.filter(|name| screen.buttons(&[name]) == [1])
				.filter(pressed)
				.collect::<Vec<_>>();
			assert_eq!(shown, on, "{case}");
			let waits = !on.is_empty() && check.is_none();
			assert_eq!(screen.shows(none), usize::from(waits), "{case}");
			screen.press("Save draft");
			screen.settle();
			let rule = &sent::<SaveAction>().draft.proof_rules[0];
			let ProofCheck::Media { local_check, .. } = &rule.check else {
				panic!("{case}: {:?}", rule.check);
			};
			assert_eq!(local_check, &check, "{case}");
		}
	}

	/// What was pressed is gone after some of these, or has another place.
	#[test]
	fn the_focus_stays_with_what_a_press_in_a_quick_check_did() {
		let l = L10n::new(&[]);
		let mut draft = ready();
		let check = draft.proof_rules[0].check.clone();
		let mut sound = ProofRule::new(ProofKind::Audio, "Call out", "Call out at the top.");
		sound.check = check;
		draft.proofs.push(ProofKind::Audio);
		draft.proof_rules.push(sound);
		let mut screen = Screen::editing(draft);
		let mut led = Led::default();
		let first = |screen: &Screen, names: [&str; 2]| {
			let [one, other] = names.map(|name| screen.ui.find(&button(name)).unwrap().frame);
			(one.y, one.x) < (other.y, other.x)
		};
		screen.press(l.editor_quick_check_task_object());
		for (press, to) in [
			("Bicycle", "Bicycle"),
			(l.editor_quick_show_all(), "Boat"),
			("Dog", "Dog"),
			// It came first, in the place of the last one of the others.
			(l.editor_quick_show_all(), "Truck"),
			("Car", "Car"),
			(
				l.editor_quick_check_remove(),
				l.editor_quick_check_task_gesture(),
			),
		] {
			screen.press(press);
			assert_eq!(led.to(&screen.ui), to, "{press}");
			match press {
				"Bicycle" | "Car" => assert!(first(&screen, ["Person", press]), "{press}"),
				"Dog" => assert!(first(&screen, [press, "Person"])),
				_ => {}
			}
		}
		// Each proof has its own, also when the one above it goes.
		for (task, pick) in [
			(l.editor_quick_check_task_sound(), "Clapping"),
			(l.editor_quick_check_task_object(), "Person"),
		] {
			screen.press(task);
			screen.press(pick);
			assert_eq!(led.to(&screen.ui), pick);
		}
		let asked = |screen: &Screen| {
			let clapping = screen.ui.find(&button("Clapping")).unwrap();
			clapping.props.focus_request
		};
		assert!(asked(&screen).is_some());
		tick(&mut screen, "Photo");
		assert_eq!(screen.buttons(&["Person", "Clapping"]), [0, 1]);
		assert_eq!(asked(&screen), None);
	}

	/// Somebody who switches a proof off right after a press in it, or right before
	/// one, is at its switch. They stay there, also once the proof is back.
	#[test]
	fn a_proof_that_was_switched_off_leads_nowhere_once_it_is_back() {
		let l = L10n::new(&[]);
		let (thing, remove) = (
			l.editor_quick_check_task_object(),
			l.editor_quick_check_remove(),
		);
		for (before, presses) in [
			(vec![thing], ["Bicycle", "Video"]),
			(vec![thing], ["Video", "Bicycle"]),
			(vec![thing, "Bicycle"], [remove, "Video"]),
			(vec![thing, "Bicycle"], ["Video", remove]),
		] {
			let case = format!("{before:?} {presses:?}");
			let mut screen = a_video(&before);
			let led = Led(screen.focus().unwrap_or_default());
			screen.press_at_once(&presses);
			assert_eq!(screen.buttons(&[thing]), [0], "{case}");
			tick(&mut screen, "Video");
			assert_eq!(screen.buttons(&[thing]), [1], "{case}");
			assert!(led.stays(&screen.ui), "{case}");
		}
	}

	/// A phone can take two presses before it draws the form again. The second goes
	/// by what the first one did, and only what's there by then takes the focus.
	#[test]
	fn two_presses_at_once_in_a_quick_check_both_count() {
		let l = L10n::new(&[]);
		let (gesture, thing) = (
			l.editor_quick_check_task_gesture(),
			l.editor_quick_check_task_object(),
		);
		let (remove, count) = (l.editor_quick_check_remove(), l.editor_kind_movement_reps());
		let (more, all) = (l.editor_motion_more(), l.editor_quick_show_all());
		let gestures = Some(QuickTask::Gesture);
		let things = Some(QuickTask::Object);
		for (before, presses, looks_for, check, leads_to) in [
			(vec![gesture], [thing, gesture], gestures, None, None),
			(vec![thing], [remove, "Bicycle"], None, None, Some(gesture)),
			(vec![thing], [remove, thing], things, None, None),
			(vec![thing], [gesture, "Bicycle"], gestures, None, None),
			(vec![thing], [gesture, all], gestures, None, None),
			(vec![thing], ["Bicycle", gesture], gestures, None, None),
			(
				vec![thing],
				["Bicycle", count],
				things,
				Some(("bicycle", 3)),
				Some("Bicycle"),
			),
			(
				vec![thing, "Bicycle"],
				[more, more],
				things,
				Some(("bicycle", 5)),
				None,
			),
			(
				vec![thing, "Bicycle"],
				["Bicycle", "Bicycle"],
				things,
				Some(("bicycle", 3)),
				None,
			),
			(vec![thing], [all, all], things, None, Some("Boat")),
		] {
			let case = format!("{before:?} {presses:?}");
			let mut screen = a_video(&before);
			let mut led = Led(screen.focus().unwrap_or_default());
			screen.press_at_once(&presses);
			if let Some(to) = leads_to {
				assert_eq!(led.to(&screen.ui), to, "{case}");
			}
			assert!(led.stays(&screen.ui), "{case}");
			for (task, name) in [(QuickTask::Gesture, gesture), (QuickTask::Object, thing)] {
				let choice = screen.ui.find(&button(name)).unwrap();
				let on = choice.props.aria().pressed == Some(Tristate::True);
				assert_eq!(on, looks_for == Some(task), "{case}: {name}");
			}
			screen.press("Save draft");
			screen.settle();
			let rule = &sent::<SaveAction>().draft.proof_rules[0];
			let ProofCheck::Media { local_check, .. } = &rule.check else {
				panic!("{case}: {:?}", rule.check);
			};
			let sent = local_check.as_ref();
			let sent = sent.map(|check| (check.label.as_str(), check.min_frames));
			assert_eq!(sent, check, "{case}");
			if check.is_none() {
				screen.press(count);
				leaves_nothing_behind(&mut screen, &led, &case);
			}
		}
	}

	/// The form of a video, after these `presses` in its quick check.
	fn a_video(presses: &[&str]) -> Screen {
		let mut draft = ready();
		draft.proofs = vec![ProofKind::Video];
		draft.proof_rules = vec![blank(ProofKind::Video, L10n::new(&[]))];
		let mut screen = Screen::editing(draft);
		for press in presses {
			screen.press(press);
		}
		screen
	}

	/// A video that counts reps stops counting. No list is open then, and nothing that
	/// was pressed before moves the focus.
	fn leaves_nothing_behind(screen: &mut Screen, led: &Led, case: &str) {
		let l = L10n::new(&[]);
		assert_eq!(screen.buttons(&["Squats", "Bicycle"]), [1, 0], "{case}");
		screen.press(l.editor_remove_target());
		let task = l.editor_quick_check_task_object();
		assert_eq!(screen.buttons(&[task, "Bicycle"]), [1, 0], "{case}");
		assert_eq!(screen.shows(l.editor_quick_check_none()), 0, "{case}");
		assert!(led.stays(&screen.ui), "{case}");
	}

	/// Counting takes the place of the quick check, so none waits behind it, also when
	/// its old buttons are pressed once more before they go.
	#[test]
	fn a_video_that_counted_reps_starts_a_quick_check_anew() {
		let l = L10n::new(&[]);
		let (count, thing) = (
			l.editor_kind_movement_reps(),
			l.editor_quick_check_task_object(),
		);
		let (remove, all) = (l.editor_quick_check_remove(), l.editor_quick_show_all());
		for (before, presses) in [
			(vec![thing], vec![count]),
			(vec![], vec![count, thing]),
			(vec![thing], vec![count, thing]),
			(vec![thing], vec![count, "Bicycle"]),
			(vec![thing], vec![count, all]),
			(vec![thing], vec![count, remove]),
			(vec![thing], vec![remove, count]),
		] {
			let case = format!("{before:?} {presses:?}");
			let mut screen = a_video(&before);
			let led = Led(screen.focus().unwrap_or_default());
			screen.press_at_once(&presses);
			leaves_nothing_behind(&mut screen, &led, &case);
		}
	}

	/// A creator who made the check stricter means that for whatever it looks for.
	#[test]
	fn another_thing_is_checked_as_strictly_as_the_one_before() {
		let l = L10n::new(&[]);
		let mut screen = Screen::editing(ready());
		for press in [
			l.editor_quick_check_task_object(),
			"Bicycle",
			l.editor_quick_strict(),
			"Person",
			"Save draft",
		] {
			screen.press(press);
		}
		screen.settle();
		let rule = &sent::<SaveAction>().draft.proof_rules[0];
		let ProofCheck::Media { local_check, .. } = &rule.check else {
			panic!("{:?}", rule.check);
		};
		let check = local_check.as_ref().unwrap();
		assert_eq!((check.label.as_str(), check.min_score), ("person", 0.8));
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
