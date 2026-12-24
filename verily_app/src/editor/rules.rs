//! Editing state by proof kind. Unchecking a proof leaves its unfinished text
//! in the form, but only selected proofs are sent to the server.
mod labels;

pub(crate) use labels::movement_name;
pub(crate) use labels::quick_name;

use leptoskit::prelude::Element;
use leptoskit::prelude::Get;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::Set;
use leptoskit::prelude::View;
use leptoskit::rpc::client::use_rpc_query;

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
use crate::ops::ListMyApps;
use crate::theme;

#[derive(Clone, Copy)]
pub(super) struct Forms {
	state: RwSignal<Vec<Form>>,
	l10n: L10n,
}

#[derive(Clone)]
struct Form {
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

	fn finish(mut self, l: L10n) -> Result<ProofRule, &'static str> {
		let rule = &mut self.rule;
		if rule.title.trim().is_empty() || rule.instructions.trim().is_empty() {
			return Err(l.editor_field_required());
		}
		if let Some(recording) = &mut rule.recording {
			recording.min_seconds = self
				.shortest
				.trim()
				.parse()
				.map_err(|_| l.editor_seconds_invalid())?;
			recording.max_seconds = self
				.longest
				.trim()
				.parse()
				.map_err(|_| l.editor_seconds_invalid())?;
			if recording.min_seconds < 3
				|| recording.max_seconds > 300
				|| recording.min_seconds > recording.max_seconds
			{
				return Err(l.editor_seconds_invalid());
			}
		}
		match &mut rule.check {
			ProofCheck::Partner { app_id, .. } if app_id.is_empty() => {
				return Err(l.editor_app_missing());
			}
			ProofCheck::Media {
				prompt,
				local_check,
			} => {
				let length = prompt.trim().chars().count();
				if !(10..=2000).contains(&length)
					&& !(length == 0 && (self.legacy_manual || local_check.is_some()))
				{
					return Err(l.editor_verifier_prompt_invalid());
				}
			}
			ProofCheck::Repetitions { repetitions, .. } => {
				*repetitions = self
					.count
					.trim()
					.parse()
					.ok()
					.filter(|v| (1..=1000).contains(v))
					.ok_or_else(|| l.editor_movement_target_invalid())?;
			}
			_ => {}
		}
		Ok(self.rule)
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

	fn get(self, kind: ProofKind) -> Form {
		self.state
			.get()
			.into_iter()
			.find(|form| form.rule.kind == kind)
			.unwrap_or_else(|| Form::new(blank(kind, self.l10n), false))
	}

	pub(super) fn finish(self, proofs: &[ProofKind]) -> Result<Vec<ProofRule>, &'static str> {
		proofs
			.iter()
			.map(|&kind| self.get(kind).finish(self.l10n))
			.collect()
	}

	pub(super) fn fields(self, kind: ProofKind) -> Element {
		let l = use_l10n();
		let edit = Edit { forms: self, kind };
		let form = self.get(kind);
		let rule = &form.rule;
		let mut panel = View()
			.class(theme::STACK)
			.child(chrome::Title(match kind {
				ProofKind::Photo => l.editor_kind_photo(),
				ProofKind::Audio => l.editor_kind_audio(),
				ProofKind::Video => l.editor_kind_video(),
				ProofKind::Presence => l.editor_kind_location(),
				ProofKind::Movement => l.editor_kind_motion(),
				ProofKind::VenueCode => l.editor_kind_venue_code(),
				ProofKind::App => l.editor_kind_app(),
				ProofKind::Note => l.review_kind_note(),
			}))
			.child(edit.field(l.editor_proof_title_label(), &rule.title, |f| {
				Some(&mut f.rule.title)
			}))
			.child(edit.field(
				l.editor_proof_instructions_label(),
				&rule.instructions,
				|f| Some(&mut f.rule.instructions),
			));
		if let Some(recording) = rule.recording {
			panel = panel
				.child(
					edit.field(l.editor_min_seconds_label(), &form.shortest, |f| {
						Some(&mut f.shortest)
					}),
				)
				.child(
					edit.field(l.editor_max_seconds_label(), &form.longest, |f| {
						Some(&mut f.longest)
					}),
				)
				.child(
					edit.choice(l.editor_spoken_challenge(), recording.spoken_word, |f| {
						if let Some(rule) = &mut f.rule.recording {
							rule.spoken_word = !rule.spoken_word;
						}
					}),
				);
		}
		match &rule.check {
			ProofCheck::Standard {} => panel,
			ProofCheck::Partner { app_id, mode } => panel.child(edit.partner(app_id, *mode)),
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
					.child(edit.field(l.editor_verifier_prompt_label(), prompt, |f| {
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
	}

	fn field(
		self,
		label: &'static str,
		text: &str,
		value: fn(&mut Form) -> Option<&mut String>,
	) -> Element {
		chrome::Field::builder()
			.label(label)
			.value(text.to_owned())
			.seed(chrome::seed_for(label))
			.on_change(move |next| {
				self.update(|form| {
					if let Some(field) = value(form) {
						next.clone_into(field);
					}
				})
			})
			.build()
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
			.child(self.field(l.editor_movement_target_label(), count, |f| {
				Some(&mut f.count)
			}))
			.child(self.choice(l.editor_remove_target(), false, |f| {
				f.rule.check = ProofCheck::Media {
					prompt: String::new(),
					local_check: None,
				};
			}))
	}

	fn partner(self, selected: &str, mode: ConfirmationMode) -> Element {
		let l = use_l10n();
		let apps = use_rpc_query(|| ListMyApps {});
		if apps.is_error() {
			return chrome::Muted(l.editor_apps_failed());
		}
		let Some(apps) = apps.data() else {
			return chrome::Loading(l.editor_apps_loading());
		};
		let active: Vec<_> = apps.iter().filter(|app| app.active).collect();
		if active.is_empty() {
			return chrome::Muted(l.editor_app_none());
		}
		let choices = active
			.iter()
			.map(|app| {
				let id = app.id.clone();
				chrome::Choice::builder()
					.label(app.name.clone())
					.selected(app.id == selected)
					.seed(chrome::seed_for(&id))
					.on_press(move || {
						self.update(|f| {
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
			.child(chrome::Body(l.editor_app_picker_label()))
			.child(View().class(theme::ROW).children(choices));
		let Some(app) = active.iter().find(|app| app.id == selected) else {
			return picker.child(chrome::Muted(l.editor_app_missing()));
		};
		let modes = [
			(ConfirmationMode::Push, l.editor_app_mode_push()),
			(ConfirmationMode::Pull, l.editor_app_mode_pull()),
		]
		.into_iter()
		.map(|(value, label)| {
			self.choice(label, value == mode, move |f| {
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
				self.field(l.editor_quick_check_search(), &form.search, |f| {
					Some(&mut f.search)
				}),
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

#[cfg(test)]
mod tests {
	use leptoskit::reactive::Owner;
	use leptoskit_testing::Finder;

	use super::*;
	use crate::partner_test::button;
	use crate::partner_test::tester_with_height;

	#[test]
	fn a_creator_reads_that_people_see_what_a_quick_check_looks_for() {
		let mut ui =
			tester_with_height(|| Forms::remember("seen").fields(ProofKind::Photo), 4000.0);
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
			};
			edit.update(|form| form.count.clear());
			assert!(forms.finish(&[ProofKind::Video]).is_err());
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
			assert!(forms.finish(&[ProofKind::App]).is_err());
			assert!(forms.finish(&[ProofKind::Video]).is_err());
		});
	}
}
