//! The action editor, shared by `/actions/new`, `/actions/:action/edit` and
//! `/actions/:action/copy`: starter templates, plain-language AI draft helper,
//! multi-proof picker, place radius + optional coordinates, reward escrow
//! funding, publishing, pause/resume, and rotating venue code generation.

mod budget;
mod copy;
mod funding;
mod notes;
mod notice;
mod pin_map;
mod place;
mod problems;
mod proofs;
mod replace;
mod rules;
mod schedule;
mod status;
mod unnamed;
mod venue_code;

pub(crate) use copy::make_copy;
pub(crate) use copy::post_action;
pub(crate) use rules::movement_name;
pub(crate) use rules::quick_name;
pub(crate) use status::preview;
pub(crate) use status::refresh;
#[cfg(test)]
pub(crate) use status::tests::{call, mutation_scope, server_answers, server_answers_late};
pub(crate) use venue_code::drawing as qr_drawing;

use leptoskit::component;
use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::FocusRequest;
use leptoskit::prelude::For;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::GetUntracked;
use leptoskit::prelude::Reveal;
use leptoskit::prelude::RwSignal;
use leptoskit::prelude::ScrollAlign;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryObserverOptions;
use leptoskit::query::use_query_client;
use leptoskit::query::use_query_with;
use leptoskit::reactive::use_context;
use leptoskit::rpc::FnError;
use leptoskit::rpc::client::Args;
#[cfg(not(test))]
use leptoskit::rpc::client::action_scope;
#[cfg(not(test))]
use leptoskit::rpc::client::mutation_scope;
use verily_ink::sketches;

use self::funding::is_written;
use self::notice::Way;
use self::problems::{Issue, Length, Problem, Problems, Spot, passed};
use self::proofs::Proofs;
use self::replace::{Beside, By, Replacing, Written};
#[cfg(test)]
use self::status::tests::mutation_scope as action_scope;
use crate::chrome;
use crate::handoff;
use crate::handoff::Device;
use crate::l10n::L10n;
use crate::l10n::use_l10n;
use crate::live::motion_target;
use crate::model::ActionDraftSuggestion;
use crate::model::ActionTemplateItem;
use crate::model::DraftFunding;
use crate::model::DraftInput;
use crate::model::DraftSaved;
use crate::model::DraftSchedule;
use crate::model::DraftStatus;
use crate::model::PhoneMotion;
use crate::model::ProofKind;
use crate::ops::DraftActionFromPrompt;
use crate::ops::GetDraft;
use crate::ops::ListTemplates;
use crate::ops::PauseAction;
use crate::ops::PublishAction;
use crate::ops::SaveAction;
use crate::routes::Action;
use crate::routes::EditAction;
use crate::routes::Navigation;
use crate::scroll::readdress;
use crate::state::Store;
use crate::state::query_scope;
use crate::state::remember;
use crate::state::use_rpc_query;
use crate::state::visit_options;
use crate::theme;
use crate::theme::Role;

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

/// What the form starts from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Start {
	/// Nothing: a new action.
	Blank,
	/// The creator's own action: editable while it's a draft, and as published
	/// after that.
	Own(String),
	/// Another action of theirs: a new one that says the same.
	Copy(String),
}

/// Optional drafting aids. Closing one leaves every input intact.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Starter {
	Prompt,
	Templates,
}

/// What a press goes on to once what the form says is stored.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Next {
	Preview,
	Publish,
}

/// How far a press that needs the form to be stored is. A browser draws the form
/// after every write, also halfway through a press, so only the answer to the save
/// says that it can go on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
	/// The save is on its way.
	Saves,
	/// It's still on its way, but the form is in use again.
	Stays,
	/// It went through, or nothing had to be saved, so the press goes on.
	Stored,
}

/// What the buttons go by that can ask before the form is filled.
const PROMPT: &str = "prompt";
const TEMPLATES: &str = "templates";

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

/// Writes a new draft, or opens the creator's own action.
#[component]
pub fn Editor(start: Start, navigation: Navigation) -> Element {
	let l10n = use_l10n();
	let key = match &start {
		Start::Blank => copy::blank_key(),
		Start::Own(id) => status::own_action_key(id),
		Start::Copy(id) => copy::copy_key(id),
	};
	let (own, copy_of) = match start {
		Start::Blank => (None, None),
		Start::Own(id) => (Some(id), None),
		Start::Copy(id) => (None, Some(id)),
	};
	let title = remember(&format!("{key}.title"), String::new);
	let summary = remember(&format!("{key}.summary"), String::new);
	let place = remember(&format!("{key}.place"), String::new);
	let radius = remember(&format!("{key}.radius"), || RADIUS_METERS);
	let pin = place::Pin::new(&key);
	let reward = remember(&format!("{key}.reward"), String::new);
	let schedule = schedule::Schedule::new(&key);
	let proofs = Proofs::new(&key);
	let rules = rules::Forms::remember(&key);
	let motion = remember(&format!("{key}.motion"), || None::<PhoneMotion>);
	let keep_motion = remember(&format!("{key}.keep_motion"), || false);
	let prompt_text = remember(&format!("{key}.prompt"), String::new);
	let saved_venue = remember(&format!("{key}.saved_venue"), || None::<String>);
	let status = remember(&format!("{key}.status"), DraftStatus::default);
	let confirming = remember(&format!("{key}.confirming"), || false);
	// The buttons, the question before it goes live, and how it's doing take each
	// other's place. What was pressed is gone then, and the focus with it.
	let steps_focus = remember(&format!("{key}.steps"), || status::StepsFocus {
		news: FocusRequest::new(),
		button: FocusRequest::new(),
		question: Reveal::new(),
	})
	.get();
	// What was typed when the focus went to a button that can still go: an answer
	// that's on its way takes it, or the read after a failure, which can say that it
	// went through after all. Once anything else is typed, the focus is there.
	let at_button = remember(&format!("{key}.at_button"), || None);
	// What was typed when the form was last sent.
	let sent_form = remember(&format!("{key}.sent_form"), || None::<(Written, Beside)>);
	// The press whose save is on its way, what it goes on to, and how far it is.
	let pressed = remember(&format!("{key}.pressed"), || None::<(Option<Next>, Step)>);
	let saved_form = status::Saved::new(&key);
	let synced = remember(&format!("{key}.synced"), || None::<u64>);
	let reread = remember(&format!("{key}.reread"), || None::<i64>);
	let notice = notice::Notice::new(&key);
	// What it said is over with the visit: the action can have changed since.
	remember_keyed(&key, || {
		notice.set(String::new());
		proofs.settle();
		at_button.set(None);
		pressed.set(None);
	});
	// What a template or an AI draft answers, up there where it was asked for. A
	// draft can take its time, so that waits for a later visit.
	let started = notice::Notice::new(&format!("{key}.started"));
	let funding = funding::Funding::new(&key, schedule, notice);
	let problems = Problems::new(&key);
	// The stored version this form is based on. Every request about the draft
	// names it, and the server refuses one that isn't the current version.
	let revision = remember(&format!("{key}.revision"), || None::<i64>);
	// Another version is stored by now, and this form holds unsaved edits.
	let outdated = remember(&format!("{key}.outdated"), || false);
	let is_new = own.is_none();
	let is_copy = copy_of.is_some();
	let new_id = is_new.then(|| status::new_draft_id(&key));
	let unanswered = status::Unanswered::new(&key);
	// The answer to a first save can get lost. The list may know the draft by the
	// time its creator comes back to this address.
	if is_new && let Some(store) = use_context::<Store>() {
		let client = use_query_client();
		remember_keyed(&key, || status::is_known_saved(&store, &client, &key));
	}
	let saved_id = remember(&format!("{key}.saved"), move || own);
	// The version that the save on its way is about. A first one makes version 1.
	let replaced = remember(&format!("{key}.replaced"), || 1_i64);
	// Signing out drops the form, and an answer can still come after that. Reading
	// a signal that's gone would stop the whole app.
	let is_gone = move || revision.try_get_untracked().is_none();
	// What the server has from here on, whatever has been typed since. Says whether
	// it's any news: when an answer comes late, the form can show a newer version by
	// then, or be waiting for the one that somebody asked for.
	let keep = move |draft: DraftInput, saved: DraftSaved| {
		if is_gone() {
			return false;
		}
		let is_awaited = saved_id.get().is_some() && revision.get().is_none();
		if is_awaited || revision.get() > Some(saved.revision) {
			return false;
		}
		revision.set(Some(saved.revision));
		replaced.set(saved.revision);
		saved_form.set(Some(draft.clone()));
		saved_venue.set(
			draft
				.proofs
				.contains(&ProofKind::VenueCode)
				.then_some(draft.title),
		);
		schedule
			.saved
			.set(draft.schedule.map(|terms| (draft.reward_amount, terms)));
		saved_id.set(Some(saved.id));
		true
	};
	// The app found the draft without that answer. Its first version says what was
	// sent, so a newer one can replace that, but not what was typed since.
	if let Some((id, revision)) = saved_id.get().zip(revision.get())
		&& let Some(first) = unanswered.take_first()
	{
		keep(first, DraftSaved { id, revision });
	}
	// Once it's saved, a reload and coming back should find this action and not a
	// blank form. Another form can hold it by now, and then this one stays, with
	// what was typed in it.
	if is_new
		&& let Some(action) = saved_id.get()
		&& status::own_action_key(&action) == key
	{
		readdress(&navigation, EditAction { action });
	}
	// What the action said that this one is a copy of, once that's filled in.
	let original = remember(&format!("{key}.original"), || None::<DraftInput>);

	// A new action has nothing to read until it's saved.
	let drafts = query_scope::<GetDraft>();
	let stored = move || {
		saved_id
			.get()
			.map(|action_id| Args::new(GetDraft { action_id }))
	};
	let options = stored().map_or_else(QueryObserverOptions::new, |draft| {
		visit_options(&drafts, &draft)
	});
	let existing = use_query_with(drafts.clone(), stored, options);
	let saved = existing.data();
	let last_read = saved.as_ref().and_then(|draft| draft.revision);
	// It's read once, so what becomes of it leaves the copy alone.
	let copied = move || {
		copy_of
			.clone()
			.filter(|_| original.get().is_none())
			.map(|action_id| Args::new(GetDraft { action_id }))
	};
	let options = copied().map_or_else(QueryObserverOptions::new, |draft| {
		visit_options(&drafts, &draft)
	});
	let source = use_query_with(drafts, copied, options);
	let saved_radius = saved
		.as_ref()
		.or(original.get().as_ref())
		.map(|draft| draft.radius_meters);

	// The form as the server would store it, or everything to fix first, in
	// page order.
	let compose = move |saving: bool| -> Result<DraftInput, Vec<Problem>> {
		let mut found = Vec::new();
		found.extend(Length::TITLE.check(Spot::Title, &title.get()));
		found.extend(Length::DESCRIPTION.check(Spot::Description, &summary.get()));
		found.extend(Length::NAME.check(Spot::Place, &place.get()));
		let chosen = proofs.get();
		let located = chosen.contains(&ProofKind::Presence);
		let point = passed(pin.for_save(located, radius.get()), &mut found);
		if chosen.is_empty() {
			found.push(Problem::new(Spot::Proofs, Issue::NoProof));
		}
		let proof_rules = passed(rules.finish(&chosen), &mut found);
		let phone = chosen.contains(&ProofKind::Movement);
		if phone && motion.get().is_none() && !keep_motion.get() {
			found.push(Problem::new(Spot::MOTION, Issue::Motion));
		}
		let terms = passed(schedule.terms(&reward.get(), saving), &mut found);
		let (Some(point), Some(proof_rules), Some(terms), true) =
			(point, proof_rules, terms, found.is_empty())
		else {
			return Err(found);
		};
		let (latitude, longitude) = point.unzip();
		Ok(DraftInput {
			id: saved_id.get(),
			revision: revision.get(),
			status: DraftStatus::Draft,
			title: title.get(),
			summary: summary.get(),
			place_name: place.get(),
			radius_meters: radius.get(),
			reward_amount: reward.get(),
			schedule: Some(terms),
			proofs: chosen,
			proof_rules,
			motion: if phone { motion.get() } else { None },
			latitude,
			longitude,
		})
	};

	// Whether the form is what was last saved.
	let is_saved = move || compose(false).is_ok_and(|form| saved_form.matches(&form));
	// The form as it's typed, down to a space that wouldn't be stored.
	let written = move || Written {
		title: title.get(),
		summary: summary.get(),
		place: place.get(),
		pin: pin.written(),
		radius: radius.get(),
		proofs: proofs.get(),
		rules: rules.written(),
		motion: motion.get(),
		daily: schedule.daily(),
	};
	let beside = move || Beside {
		reward: reward.get(),
		description: prompt_text.get(),
		schedule: schedule.typed(),
	};
	let typed = move || (written(), beside());

	// The answer to a save got lost, and a read shows that it was stored. So that's
	// what the form is based on now, whatever has been typed since.
	if !outdated.get()
		&& !status::is_saving(&key)
		&& let Some(stored) = &saved
		&& let Some((id, revision)) = stored.id.clone().zip(stored.revision)
		&& let Some(sent) = unanswered.take_stored(stored)
		&& keep(sent, DraftSaved { id, revision })
	{
		notice.set_while(l10n.editor_saved(), is_saved);
	}

	// Every answer says where the action stands. It fills the form the first
	// time, and again with anything new, but never replaces unsaved edits. While a
	// save is on its way, only its answer says whose words a newer version has.
	let answered = existing.data_updated_at();
	if let Some(loaded) = saved
		&& synced.get() != answered
		&& !(status::is_saving(&key)
			&& status::can_edit(&loaded)
			&& revision
				.get()
				.is_some_and(|shown| loaded.revision > Some(shown)))
	{
		synced.set(answered);
		let shown = revision.get();
		let is_old = loaded.revision < shown;
		let before = at_button.get();
		let on_its_way = status::is_publishing(&key);
		if !is_old && !on_its_way {
			at_button.set(None);
		}
		// A save on its way changes what's stored, not what was typed since. And what
		// the phone is about to find isn't saved either.
		let unsaved = shown.is_some()
			&& status.get().is_draft()
			&& !schedule.locked()
			&& (status::is_saving(&key) || pin.locating() || !is_saved());
		if is_old {
			// It was read before the last save and arrived after it, so it says
			// nothing new: versions only go up. Whoever opens or copies the draft
			// next would see it, though, so it's read again. Once, because a
			// server that went back to an older state never says anything newer.
			if reread.get() != shown {
				reread.set(shown);
				existing.invalidate();
			}
		} else if unsaved {
			// It's published, or its funding has started: no save can succeed.
			if !status::can_edit(&loaded) {
				problems.show(Vec::new());
				// The buttons go, and what they said goes with them. What the form
				// says to a tap after that stays.
				if !outdated.get() {
					notice.set(String::new());
				}
				outdated.set(true);
			}
		} else if shown != loaded.revision
			|| status.get() != loaded.status
			|| loaded
				.schedule
				.as_ref()
				.is_some_and(|terms| terms.funding != schedule.funding.get())
		{
			// Nothing asks for the funding once it's there, and why the action
			// couldn't go live is no news once it did.
			let funded = loaded
				.schedule
				.as_ref()
				.is_some_and(|terms| terms.funding == DraftFunding::Locked);
			if shown.is_some()
				&& (shown != loaded.revision || status.get() != loaded.status || funded)
			{
				notice.set(if status::can_edit(&loaded) {
					l10n.editor_newer_shown().to_owned()
				} else {
					String::new()
				});
			}
			revision.set(loaded.revision);
			outdated.set(false);
			let asked = confirming.get();
			confirming.set(false);
			let stays = status.get() == loaded.status
				&& (asked || before.as_ref().is_some_and(|before| *before == typed()));
			if (asked || before.is_some()) && status.get() != loaded.status {
				steps_focus.news.request();
			} else if asked {
				steps_focus.button.request();
			}
			status.set(loaded.status);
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
			keep_motion
				.set(loaded.motion.is_none() && loaded.proofs.contains(&ProofKind::Movement));
			motion.set(loaded.motion);
			proofs.load(loaded.proofs);
			saved_form.set(compose(false).ok());
			at_button.set((stays && on_its_way).then(typed));
			problems.show(Vec::new());
			started.set(String::new());
		}
	}
	// Its reward has ended and it has closed. It can't go live any more, and its
	// dates can't change.
	let is_over = move || schedule.funding.get() == DraftFunding::Ended && schedule.has_closed();
	let show_over = move || {
		notice.set_with(l10n.editor_closed_unpublished().to_owned(), Way::ANEW);
	};
	let unfunded = move || !reward.get().trim().is_empty() && !schedule.funding.get().was_funded();
	let ended_unfunded = move || unfunded() && schedule.has_ended();
	let closed_unfunded = move || unfunded() && schedule.has_closed();
	// A confirmation asks about the form as it is, so it holds still too.
	let asked_or_published = move || confirming.get() || !status.get().is_draft();
	let can_change = move || !asked_or_published() && !schedule.locked();
	let show_closed = move || problems.show(vec![Problem::new(Spot::Closes, Issue::ClosesPassed)]);
	// Whether it can't go live because it has closed. Then that's said at the date,
	// which can still change.
	let refuses_closed = move || {
		if closed_unfunded() && !schedule.locked() {
			show_closed();
		} else if schedule.has_closed() && can_change() {
			// Saving allows it, so this shows like a refusal by the server, which no
			// check of the form settles.
			problems.refuse(problems::refused("draftClosed", None));
		} else {
			return false;
		}
		notice.set(String::new());
		true
	};
	let ask = move || {
		notice.set(String::new());
		confirming.set(true);
		steps_focus.news.request();
		steps_focus.question.request();
	};
	let preview = saved_id
		.get()
		.map(|action| status::preview(navigation.clone(), action));
	// What a press on Publish comes to once what's stored is what the form says. It
	// never saves, so a press saves once at most.
	let publish_stored = {
		let (funding, client) = (funding.clone(), use_query_client());
		move || {
			// A save can take hours without a connection, so it can have closed since.
			if refuses_closed() {
				return;
			}
			// How to fund a reward takes room above the buttons once it's saved.
			if unfunded() {
				notice.reveal.request();
			}
			if funding.is_checking() {
				notice.set(l10n.escrow_checking().to_owned());
			} else if funding.is_mismatched() {
				notice.set(l10n.editor_escrow_mismatch().to_owned());
			} else if (ended_unfunded() || closed_unfunded()) && schedule.locked() {
				notice.set_while(l10n.editor_reward_waiting(), move || {
					(ended_unfunded() || closed_unfunded()) && schedule.locked()
				});
			} else if funding.is_off() && unfunded() {
				let still_off = funding.still_refuses_all();
				notice.set_while(l10n.editor_reward_unavailable(), move || {
					unfunded() && still_off()
				});
			} else if ended_unfunded() {
				notice.set_while(l10n.editor_reward_end_passed(), ended_unfunded);
			} else if unfunded() {
				notice.set_while(l10n.editor_fund_first(), unfunded);
				// It may have been funded elsewhere since this was read. By now a browser
				// has drawn the notice, and what this draw read it with is gone.
				if let Some(draft) = stored() {
					drop(client.invalidate_query(&query_scope::<GetDraft>(), &draft));
				}
			} else if is_over() {
				show_over();
			} else {
				ask();
			}
		}
	};
	// A press goes on from here and not from the answer to the save: whoever has left
	// the form doesn't get here, and a new draft has the address by now that "Edit"
	// and Back lead to. Whoever does something else on the form meanwhile stays, also
	// when that's undone again. On a phone that can also be right after the press,
	// before the form is drawn.
	let is_in_use = move || sent_form.get() != Some(typed()) || pin.locating();
	match pressed.get() {
		Some((next, Step::Saves)) if is_in_use() => pressed.set(Some((next, Step::Stays))),
		Some((next, Step::Stored)) => {
			pressed.set(None);
			// Another version can be stored by now. The form tells, or shows it.
			if !outdated.get() && last_read <= revision.get() && !is_in_use() {
				match next {
					Some(Next::Preview) => {
						if let Some(preview) = &preview {
							preview();
						}
					}
					// It can have been published elsewhere, with the same words.
					Some(Next::Publish) if !status.get().is_draft() => {}
					Some(Next::Publish) => publish_stored(),
					// A reward that was saved can be funded now, above the buttons.
					None => notice.reveal.request(),
				}
			}
		}
		_ => {}
	}
	// Fills the form with what isn't stored as this action. Nothing the form
	// remembers about a stored one comes along.
	let fill = move |draft: DraftInput| {
		title.set(draft.title);
		summary.set(draft.summary);
		place.set(draft.place_name);
		radius.set(draft.radius_meters);
		pin.load(draft.latitude, draft.longitude);
		rules.load(draft.proof_rules, false);
		motion.set(draft.motion);
		proofs.load(draft.proofs);
	};
	// An answer that's out of date is on its way again, and that one counts.
	if let Some(source) = source.data().filter(|_| !source.is_stale())
		&& original.get().is_none()
	{
		if let Some(terms) = &source.schedule {
			schedule.copy(&source.reward_amount, terms);
		}
		reward.set(source.reward_amount.clone());
		fill(source.clone());
		original.set(Some(source));
	}
	// Until the action arrives there is nothing true to show about it.
	let awaited = if is_copy && original.get().is_none() {
		Some(source)
	} else {
		(saved_id.get().is_some() && revision.get().is_none()).then_some(existing)
	};
	if let Some(action) = awaited {
		return chrome::Page(
			Fragment::new().with(if action.is_error() && !action.is_fetching() {
				chrome::Failed(l10n.editor_load_failed(), l10n.dialog_retry(), move || {
					action.refetch();
				})
			} else {
				chrome::Loading(l10n.editor_loading())
			}),
		);
	}
	if let Some(action_id) = saved_id.get().filter(|_| status.get().is_draft()) {
		funding.resume(&action_id);
	}
	problems.settle(|| compose(true).err().unwrap_or_default());
	notice.settle();
	started.settle();
	let fixed = !can_change();
	// Locked reward terms already dim their own fields.
	let dim_terms = asked_or_published() && !schedule.locked();

	let starter = remember(&format!("{key}.starter"), || None::<Starter>);
	let templates = use_rpc_query(|| ListTemplates {});
	let replacing = Replacing::new(&key, written);
	let notes = notes::Notes::new(&key);
	let filled = move |by| {
		replacing.fill(by, written());
		problems.clear_refused_proofs();
		started.set(l10n.editor_draft_ready().to_owned());
	};
	let use_template = move |template: ActionTemplateItem| {
		fill(DraftInput {
			title: template.title,
			summary: template.summary,
			place_name: template.place_name,
			radius_meters: template.radius_meters,
			proofs: template.proofs,
			proof_rules: template.proof_rules,
			motion: template.motion,
			..DraftInput::blank()
		});
		filled(By::Template);
		started.reveal.request();
		notes.clear();
		// The button that was pressed goes with the list.
		starter.set(None);
		replacing.focus(TEMPLATES);
	};
	let start_from = move |template: &ActionTemplateItem| {
		if replacing.returns_to_draft() {
			starter.set(Some(Starter::Prompt));
			return;
		}
		let question = l10n.editor_replace_with_template(&template.title);
		let (id, template) = (template.id.clone(), template.clone());
		replacing.press(By::Template, written(), &id, question, move || {
			use_template(template.clone());
		});
	};
	let use_draft = move |suggestion: ActionDraftSuggestion| {
		notes.set(suggestion.assumptions, suggestion.safety_notes);
		schedule.suggest(suggestion.draft.schedule.clone());
		problems.clear(Spot::TimeZone);
		fill(suggestion.draft);
		filled(By::Draft);
	};
	let ai_draft = crate::state::mutation(
		&format!("{key}.draft"),
		action_scope::<DraftActionFromPrompt>()
			.with_on_success(move |args| {
				if is_gone() || !can_change() {
					return;
				}
				if replacing.is_agreed(&written()) {
					let is_typing = replacing.is_typing(&written(), &beside());
					use_draft(args.data);
					if !is_typing {
						started.reveal.request();
					}
				} else {
					// What a template said here is about what it filled in.
					started.set(String::new());
					starter.set(Some(Starter::Prompt));
					replacing.ask(
						PROMPT,
						l10n.editor_replace_changed().to_owned(),
						move || {
							use_draft(args.data.clone());
							started.reveal.request();
						},
					);
				}
			})
			.with_on_error(move |args| {
				if is_gone() {
					return;
				}
				started.set(draft_error(args.error.message(), &l10n).to_owned());
				if !replacing.is_typing(&written(), &beside()) {
					started.reveal.request();
				}
			}),
	);
	// A description that nothing was drafted from is only here.
	let is_described = || {
		let prompt = prompt_text.get();
		let used = ai_draft.variables().filter(|_| ai_draft.is_success());
		!prompt.trim().is_empty() && used.is_none_or(|used| used.prompt != prompt)
	};
	// The first save makes this another page, but nothing on it may move, so this
	// is settled once a visit. And what becomes of an AI draft has to be seen,
	// wherever the action is opened. What shows for that stays for the visit.
	let is_stored = saved_id.get().is_some();
	let has_starters = remember_keyed(&key, || !(is_stored || is_copy) || is_described());
	if !has_starters.get() && (replacing.is_asking() || !started.text().is_empty()) {
		has_starters.set(true);
	}
	let offers_starters = has_starters.get() && status.get().is_draft();
	let can_ask_for_draft = move || {
		let too_short = move || prompt_text.get().trim().chars().count() < 20;
		if too_short() {
			started.set_while(l10n.editor_prompt_too_short(), too_short);
			started.reveal.request();
		}
		!too_short() && !ai_draft.is_pending()
	};
	let ask_for_draft = move || {
		if can_ask_for_draft() {
			replacing.agree(written(), beside());
			ai_draft.mutate(DraftActionFromPrompt {
				prompt: prompt_text.get(),
			});
		}
	};
	let draft_it = move || {
		started.set(String::new());
		if !replacing.returns_to_draft() && can_ask_for_draft() {
			let question = l10n.editor_replace_with_draft().to_owned();
			replacing.press(By::Draft, written(), PROMPT, question, ask_for_draft);
		}
	};

	let show_error = move |error: &FnError, sent: Option<&DraftSchedule>| {
		let code = error.message();
		// Its payouts can end when it closes, and then both have passed.
		if code == "poolEnded" && schedule.has_closed() {
			show_over();
			return;
		}
		let found = problems::refused(code, sent);
		// A form that can't change has no field to fix.
		if can_change() && !found.is_empty() {
			// What was refused can be gone from the form by now. What's there instead
			// isn't known to be wrong, only not saved.
			let (then, now) = (sent_form.get(), typed());
			if code == "invalidTimeZone"
				&& let Some((_, then)) = &then
			{
				schedule.refuse_zone(&then.schedule);
			}
			let is_there = |problem: &Problem| {
				let then = then.as_ref();
				then.is_none_or(|then| replace::is_still_there(*problem, then, &now))
			};
			let left: Vec<_> = found.into_iter().filter(is_there).collect();
			notice.set(if left.is_empty() {
				l10n.error_action_invalid().to_owned()
			} else {
				String::new()
			});
			problems.refuse(left);
			return;
		}
		// A funded draft can't change any more, so the way out is on other pages.
		let funded = status.get().is_draft() && schedule.funding.get().was_funded();
		let ways: &[Way] = match code {
			"rewardEndsBeforeOpening" => &[Way::Reward],
			"rewardAfterClosing" => Way::ANEW,
			"appUnavailable" if funded => Way::ANEW,
			_ => &[],
		};
		let text = match (found.first(), code) {
			(_, "appUnavailable") => l10n.editor_app_unavailable().to_owned(),
			// Its reward is funded, so none of its dates can still move.
			(_, "rewardEndsBeforeOpening") => l10n
				.editor_reward_end_before_opening_unpublished()
				.to_owned(),
			(_, "rewardAfterClosing") => l10n.editor_reward_closed_unpublished().to_owned(),
			(Some(problem), _) => problem.issue.text(&l10n),
			(None, "unsafeText") => l10n.error_action_unsafe_text().to_owned(),
			(None, code) => status::refusal(code, !reward.get().trim().is_empty(), &l10n)
				.unwrap_or_else(|| match error {
					FnError::Invalid(_) => l10n.error_action_invalid(),
					// It may well have been stored, and only the answer got lost.
					_ => l10n.error_generic(),
				})
				.to_owned(),
		};
		notice.set_with(text, ways);
	};
	// Takes the question away, and says whether it was still there.
	let close_question = move || {
		let asked = confirming.get();
		confirming.set(false);
		asked
	};
	// Whether an answer takes what has the focus away. A read can have closed the
	// question before that. Its creator may be typing by now, and then the focus
	// stays where it is.
	let moves_focus = move || {
		let before = at_button.get();
		at_button.set(None);
		close_question() || before.is_some_and(|before| before == typed())
	};
	let go_to_button = move || {
		steps_focus.button.request();
		at_button.set(Some(typed()));
	};
	let cancel = move || {
		if close_question() {
			steps_focus.button.request();
		}
	};
	let publish = crate::state::mutation(
		&format!("{key}.publish"),
		mutation_scope::<PublishAction>()
			.with_on_error(move |args| {
				if is_gone() {
					return;
				}
				let moves = moves_focus();
				let sent = schedule.saved.get().map(|(_, terms)| terms);
				show_error(&args.error, sent.as_ref());
				if moves && !problems.focus() {
					go_to_button();
				}
				status::refresh(&args.client);
			})
			.with_on_success(move |args| {
				if is_gone() {
					return;
				}
				let moves = moves_focus();
				let focus = if args.data.is_live() {
					status.set(DraftStatus::Live);
					notice.set(String::new());
					steps_focus.news
				} else {
					notice.set(l10n.editor_fund_first().to_owned());
					steps_focus.button
				};
				if moves {
					focus.request();
				}
				status::refresh(&args.client);
			}),
	);
	let save = crate::state::mutation(
		&format!("{key}.save"),
		MutationScope::new(move |save: SaveAction| {
			replaced.set(save.draft.revision.unwrap_or(1));
			unanswered.send(save, keep)
		})
		.with_on_error(move |args| {
			if is_gone() {
				return;
			}
			pressed.set(None);
			// By now the form can show what was in the way: a newer version, or that
			// nobody can edit it any more.
			let is_shown = revision.get() > Some(replaced.get())
				|| !status.get().is_draft()
				|| schedule.locked();
			let code = args.error.message();
			// Something else may be stored by now than what the form was based on. So
			// nothing counts as saved until an answer or a read says what is, not even
			// the words from before when somebody types them again. A save that changed
			// nothing leaves no doubt about the words. What got lost can be the save
			// before this one, which goes out first.
			let sent = match code {
				"revisionConflict" => Some(args.variables.draft.clone()),
				_ => unanswered.lost(),
			};
			if !is_shown && sent.is_some_and(|sent| !saved_form.matches(&sent)) {
				saved_form.set(None);
			}
			match code {
				"revisionConflict" | "rewardTermsLocked" if is_shown => {}
				"revisionConflict" | "rewardTermsLocked" => outdated.set(true),
				_ => show_error(&args.error, args.variables.draft.schedule.as_ref()),
			}
			status::refresh(&args.client);
		})
		.with_on_success(move |args| {
			if is_gone() {
				return;
			}
			let stored = keep(args.variables.draft, args.data);
			if stored {
				notice.set_while(l10n.editor_saved(), is_saved);
			}
			status::refresh(&args.client);
			// Last, because the press goes on right here in a browser.
			pressed.set(match pressed.get() {
				Some((next, Step::Saves)) if stored => Some((next, Step::Stored)),
				_ => None,
			});
		}),
	);
	// Funding fixes the whole draft, so every edit has to be saved by then.
	let can_fund = move || {
		!confirming.get() && !outdated.get() && schedule.can_fund(&reward.get()) && is_saved()
	};
	let pause = crate::state::mutation(
		&format!("{key}.pause"),
		mutation_scope::<PauseAction>()
			.with_on_error(move |args| {
				if is_gone() {
					return;
				}
				if moves_focus() {
					go_to_button();
				}
				show_error(&args.error, None);
				status::refresh(&args.client);
			})
			.with_on_success(move |args| {
				if is_gone() {
					return;
				}
				if moves_focus() {
					steps_focus.news.request();
				}
				status.set(if args.data.paused {
					DraftStatus::Paused
				} else {
					DraftStatus::Live
				});
				notice.set(String::new());
				status::refresh(&args.client);
			}),
	);
	// Asked again at every press: two can come before the page redraws.
	let publishing = move || publish.is_pending() || pause.is_pending();
	let set_paused = move |paused: bool| {
		if !publishing()
			&& let Some(action_id) = saved_id.get()
		{
			// Pause itself was pressed. Publish asks first.
			at_button.set(paused.then(typed));
			pause.mutate(PauseAction { action_id, paused });
		}
	};
	let show_ended = move || problems.show(vec![Problem::new(Spot::Ends, Issue::EndsTooSoon)]);

	let action = saved_id.get().unwrap_or_default();
	let copy = make_copy(navigation.clone(), action.clone());
	let unnamed = unnamed::notice(&navigation);
	let view = {
		let navigation = navigation.clone();
		move || {
			navigation.navigate(Action {
				action: action.clone(),
			});
		}
	};

	let (heading, subtitle) = if !status.get().is_draft() {
		(l10n.action_creator_title(), l10n.editor_read_only().into())
	} else if saved_id.get().is_some() {
		(l10n.editor_edit_title(), l10n.editor_edit_subtitle().into())
	} else {
		(
			l10n.editor_new_title(),
			original.get().map_or_else(
				|| l10n.editor_new_subtitle().into(),
				|original| l10n.editor_copy_of(&original.title),
			),
		)
	};

	let steps = if outdated.get() {
		status::outdated(move || {
			// The answer to the first save got lost, but the draft is there.
			if saved_id.get().is_none() {
				saved_id.set(new_id.and_then(|id| id.get()));
			}
			existing.refetch();
			revision.set(None);
		})
	} else if confirming.get() {
		status::confirmation(
			steps_focus,
			&title.get(),
			status.get().is_draft().then(|| schedule.funding.get()),
			unnamed,
			publishing(),
			cancel,
			move || {
				if status.get() == DraftStatus::Paused {
					set_paused(false);
				} else if !publishing() && is_over() {
					// It closed while the page asked.
					cancel();
					show_over();
				} else if status.get().is_draft() && !schedule.locked() && !is_saved() {
					// It asked about something else than what would go live.
					cancel();
				} else if !publishing()
					&& let Some((action_id, revision)) = saved_id.get().zip(revision.get())
				{
					sent_form.set(Some(typed()));
					publish.mutate(PublishAction {
						action_id,
						revision,
						with_reward: schedule.funding.get() == DraftFunding::Locked,
					});
				}
			},
		)
	} else if status.get().is_draft() {
		let is_saving = save.is_pending();
		// A read can close the question before the answer to it is there.
		let is_busy = move || save.is_pending() || publishing();
		let save_off = is_busy() || schedule.locked() || pin.locating();
		let submit = move |next: Option<Next>| {
			if is_busy() {
				return;
			}
			notice.set(String::new());
			started.set(String::new());
			match compose(true) {
				Ok(draft) => {
					problems.show(Vec::new());
					if let Some(terms) = &draft.schedule {
						schedule.send(terms);
					}
					sent_form.set(Some(typed()));
					pressed.set(Some((next, Step::Saves)));
					save.mutate(SaveAction {
						draft,
						new_id: new_id.and_then(|id| id.get()),
					});
				}
				Err(found) => problems.show(found),
			}
		};
		let preview_off = is_busy() || pin.locating();
		// The page shows what's stored, so that has to be what the form says. Once
		// funding starts, it is.
		let on_preview = move || {
			if is_busy() {
				return;
			}
			match &preview {
				Some(preview) if schedule.locked() || is_saved() => preview(),
				_ => submit(Some(Next::Preview)),
			}
		};
		let publish_off = is_saving || pin.locating() || schedule.pending.get();
		// Once funding starts, what's here is what was saved.
		let on_publish = move || {
			if save.is_pending() {
				return;
			}
			notice.set(String::new());
			problems.show(Vec::new());
			match compose(false) {
				Err(found) if !schedule.locked() => problems.show(found),
				_ if refuses_closed() => {}
				Ok(draft) if !schedule.locked() && !saved_form.matches(&draft) => {
					submit(Some(Next::Publish));
				}
				_ => {
					sent_form.set(Some(typed()));
					pressed.set(Some((Some(Next::Publish), Step::Stored)));
				}
			}
		};
		// A funded draft has nothing left to save, so publishing comes next. The
		// buttons keep their places, and with them the keyboard's focus.
		let (saving, going_live) = (l10n.editor_save(), l10n.editor_publish());
		let funded = schedule.funding.get().was_funded();
		let waits = |button| is_saving && pressed.get().and_then(|(next, _)| next) == button;
		let saver = if waits(None) {
			chrome::Waiting(saving, !funded)
		} else if funded {
			chrome::Quiet(saving, move || submit(None), save_off, 223)
		} else {
			chrome::Primary(saving, move || submit(None), save_off, 223)
		};
		let previewer = if waits(Some(Next::Preview)) {
			chrome::Waiting(l10n.editor_preview(), false)
		} else {
			chrome::Quiet(l10n.editor_preview(), on_preview, preview_off, 224)
		};
		let publisher = if publishing() || waits(Some(Next::Publish)) {
			chrome::Waiting(going_live, funded)
		} else if funded {
			chrome::Primary(going_live, on_publish, publish_off, 225)
		} else {
			chrome::Quiet(going_live, on_publish, publish_off, 225)
		}
		.focus_on(steps_focus.button);
		let main = |button| View().class("grow shrink basis-36 min-w-0").child(button);
		let other = |button| View().class("min-w-0 max-w-full").child(button);
		// What comes after the save wraps together, so Publish is never on a line of
		// its own. The one that fills the row starts from its own width: with more
		// than that, it could wrap inside the pair.
		let (saver, publisher, pair) = if funded {
			let publisher = View().class("grow shrink min-w-0").child(publisher);
			(other(saver), publisher, "grow shrink basis-56 min-w-0")
		} else {
			(main(saver), other(publisher), "min-w-0 max-w-full")
		};
		View().class(theme::ROW).child(saver).child(
			View()
				.class(theme::ROW)
				.class(pair)
				.child(other(previewer))
				.child(publisher),
		)
	} else {
		status::published(
			steps_focus,
			status.get(),
			&title.get(),
			publishing(),
			view.clone(),
			move || set_paused(true),
			ask,
		)
	};

	let ways = notice.ways();
	let ways = (!ways.is_empty()).then(|| {
		let buttons = ways.iter().map(|way| match way {
			Way::Reward => chrome::Quiet(l10n.hub_reward(), view.clone(), false, 227),
			Way::Copy => chrome::Quiet(l10n.hub_copy(), copy.clone(), false, 229),
		});
		View().class(theme::ROW).class("mb-3").children(buttons)
	});

	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(heading, Some(subtitle)))
				// Its details are fixed, so changing them takes a copy.
				.with((!status.get().is_draft()).then(|| {
					View()
						.class(theme::ROW)
						.child(chrome::Quiet(l10n.hub_copy(), copy, false, 231))
				}))
				.with(offers_starters.then(|| {
					status::part("", fixed)
						.child(
							View()
								.class("pb-3")
								.child(chrome::Title(l10n.editor_start_heading())),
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
									let choice = chrome::Choice::builder()
										.label(label)
										.selected(open)
										.seed(191 + index as i64)
										.on_press(move || {
											started.set(String::new());
											starter.set((!open).then_some(aid));
										})
										.build();
									if aid == Starter::Templates {
										replacing.button(TEMPLATES, choice)
									} else {
										choice
									}
								})
								.collect::<Vec<_>>(),
							),
						)
						.children(
							started
								.answer()
								.filter(|_| starter.get() != Some(Starter::Prompt))
								.map(|answer| answer.class("pt-3")),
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
											replacing
												.with_question(
													PROMPT,
													if ai_draft.is_pending() {
														chrome::Waiting(
															l10n.editor_prompt_action(),
															false,
														)
													} else {
														chrome::Quiet(
															l10n.editor_prompt_action(),
															draft_it,
															false,
															199,
														)
													},
												)
												.children(started.answer()),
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
														let id = tpl.id.clone();
														let button = chrome::Explained(
															tpl.title.clone(),
															tpl.summary.clone(),
															format!("template-{id}"),
															move || start_from(&tpl),
														);
														// Two in a row are as tall as each
														// other, but not as the question
														// under one of them.
														let button = if replacing.is_asking() {
															button
														} else {
															button.class("grow")
														};
														replacing
															.with_question(&id, button)
															.class("min-w-0")
													},
												)
												.class(
													"grid grid-cols-1 sm:grid-cols-2 items-stretch gap-3",
												),
											),
									),
								)
								.class("mt-3")
							},
						))
						.children(notes.card(&l10n))
				}))
				.with(
					View()
						.class("flex flex-row flex-wrap items-start gap-6")
						.child(
							status::part("flex flex-col grow shrink basis-80 min-w-0 gap-3", fixed)
								.child(chrome::Card(
									201,
									Fragment::new()
										.with(section(1, l10n.editor_basics_heading(), 202))
										.with(problems.field(
											Spot::Title,
											title.get(),
											false,
											move |next| {
												title.set(next.to_owned());
											},
										))
										.with(problems.text_area(
											Spot::Description,
											summary.get(),
											move |next| {
												summary.set(next.to_owned());
											},
										)),
								))
								.child(chrome::RoleCard(
									Role::Place,
									207,
									Fragment::new()
										.with(section(2, l10n.welcome_promise_place_title(), 208))
										.with(problems.field(
											Spot::Place,
											place.get(),
											false,
											move |next| {
												place.set(next.to_owned());
											},
										))
										.with(pin.fields(
											proofs.get().contains(&ProofKind::Presence),
											radius,
											saved_radius,
											problems,
											fixed,
										)),
								))
								.child(chrome::Card(
									213,
									Fragment::new()
										.with(section(3, l10n.editor_proof_heading(), 215))
										.with(chrome::Muted(l10n.editor_proof_help()))
										.with(proofs.choices(fixed, rules, problems))
										.with(
											View().class(theme::STACK).children(
												proofs
													.get()
													.into_iter()
													.map(|kind| {
														rules.fields(kind, problems, &navigation)
													})
													.collect::<Vec<_>>(),
											),
										)
										.with(proofs.get().contains(&ProofKind::Movement).then(
											|| motion_picker(motion, keep_motion.get(), problems),
										)),
								)),
						)
						.child(
							View()
								.class("flex flex-col grow shrink basis-80 min-w-0")
								.child(status::part("", dim_terms).child(schedule.timing(problems)))
								.child(
									status::part("pt-3", dim_terms).child(chrome::RoleCard(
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
											.with(funding.unavailable(&reward.get()))
											.with(funding.asks_for(&reward.get()).then(|| {
												problems.field(
													Spot::Amount,
													reward.get(),
													schedule.locked(),
													move |next| {
														schedule.pay(next);
														reward.set(next.to_owned());
														if !is_written(next) {
															problems.clear_refused_reward();
														}
													},
												)
											}))
											.with((!reward.get().trim().is_empty()).then(|| {
												schedule.reward(&reward.get(), notice, problems)
											}))
											.with(
												funding
													.asks_for(&reward.get())
													.then(|| funding.about()),
											)
											.with(
												match schedule.funding.get() {
													DraftFunding::Ended => {
														Some(l10n.editor_reward_ended())
													}
													DraftFunding::AwaitingFunding
														if !funding.is_mismatched() =>
													{
														Some(l10n.editor_reward_waiting())
													}
													_ if schedule.locked() => {
														Some(l10n.editor_reward_locked())
													}
													_ if reward.get().trim().is_empty()
														|| asked_or_published()
														|| outdated.get()
														|| funding.is_off()
														|| can_fund() =>
													{
														None
													}
													_ if schedule.has_closed() => {
														Some(l10n.editor_reward_closed())
													}
													_ if schedule.has_ended() => {
														Some(l10n.editor_reward_end_passed())
													}
													_ => Some(l10n.editor_save_before_funding()),
												}
												.map(chrome::Muted),
											)
											.with(funding.show(
												saved_id.get().zip(revision.get()),
												&reward.get(),
												move || {
													!save.is_pending()
														&& !pin.locating()
														&& can_fund()
												},
												move || {
													if schedule.locked() {
														return;
													}
													if closed_unfunded() {
														show_closed();
													} else if ended_unfunded() {
														show_ended();
													} else {
														return;
													}
													// The pressed button is disabled from now on.
													if handoff::device() == Device::Browser {
														problems.focus();
													}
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
						.child(problems.line(&notice.text()))
						.children(ways)
						.child(steps)
						.reveal_on(notice.reveal, ScrollAlign::Nearest),
				),
		)
		.build()
}

fn motion_picker(
	motion: RwSignal<Option<PhoneMotion>>,
	keep_existing: bool,
	problems: Problems,
) -> Element {
	use PhoneMotion::{Rotation, Shake, Stillness};
	let l10n = use_l10n();
	let current = motion.get();
	let choose = move |next| {
		problems.clear(Spot::MOTION);
		motion.set(Some(next));
	};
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
					choose(target);
				}
			})
			.seed(270 + index as i64)
			.build()
	})
	.collect::<Vec<_>>();
	let wrong = problems.at(Spot::MOTION).is_some();
	let picker = View().class(theme::STACK).child(
		problems.choices(
			Spot::MOTION,
			View()
				.class(theme::ROW)
				.role(AriaRole::Group)
				.aria_label(l10n.editor_motion_type_label())
				.children(choices),
		),
	);
	let Some(target) = current else {
		let hint = if keep_existing {
			l10n.editor_motion_keep()
		} else {
			l10n.editor_motion_choose()
		};
		// The problem already says so.
		return picker.children((!wrong).then(|| chrome::Muted(hint)));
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
			.on_press(move || choose(next))
			.seed(if increase { 275 } else { 274 })
			.build()
	};
	picker.child(chrome::Body(motion_target(target))).child(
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

	/// A new action in a window this `wide`, and long enough for all of the form.
	fn new_action(wide: f32) -> WidgetTester {
		crate::test_runtime::install();
		let owner = Owner::new();
		let shared = Shared::new();
		let nav = Navigation::new(Route::NewAction);
		let render = move || {
			owner.cleanup();
			owner.with(|| crate::route(&shared, &nav))
		};
		WidgetTester::new(render, wide, 6000.0).unwrap()
	}

	/// What people do is on the left of a wide window, and when and what for on the
	/// right. A phone has one column in the same order.
	#[test]
	fn the_form_fills_both_halves_of_a_wide_window() {
		let l = L10n::new(&[]);
		for (wide, on_the_left) in [(390.0, 5), (1280.0, 3)] {
			let ui = new_action(wide);
			let parts = [
				l.editor_basics_heading(),
				l.welcome_promise_place_title(),
				l.editor_proof_heading(),
				l.editor_timing_heading(),
				l.editor_reward_heading(),
			]
			.map(|part| ui.find(&Finder::text(part)).unwrap().frame);
			let (left, right) = parts.split_at(on_the_left);
			for column in [left, right] {
				assert!(column.iter().is_sorted_by(|above, below| above.y < below.y));
				assert!(column.iter().all(|part| (part.x - column[0].x).abs() < 1.0));
			}
			if let Some(first) = right.first() {
				assert!(first.x > wide / 2.0 && (first.y - left[0].y).abs() < 1.0);
			}
		}
	}

	#[test]
	fn empty_and_filled_fields_keep_their_names_visible_above_the_input() {
		// A small phone. The conditional terms have fields too.
		let mut ui = new_action(320.0);
		let l = L10n::new(&[]);
		let input = |label| Finder::aria_role(Role::TextBox, label);
		ui.tap(&Finder::aria_role(Role::Button, l.editor_prompt_label()))
			.unwrap();
		ui.tap(&Finder::aria_role(Role::Button, l.editor_daily()))
			.unwrap();
		let change = l.editor_time_zone_change_semantic();
		ui.tap(&Finder::aria_role(Role::Button, change)).unwrap();
		ui.tap(&Finder::aria_role(Role::Button, l.editor_coordinates()))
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
			l.editor_max_completions_label(),
			l.editor_reward_amount_label(),
			l.editor_reward_max_payouts_label(),
			l.editor_reward_max_wins_label(),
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
