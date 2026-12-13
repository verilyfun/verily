//! Appearance and account, `/settings`.
//!
//! Nothing on this screen is a token, a key, or a chain address.

use leptoskit::appearance::Appearance;
use leptoskit::component;
use leptoskit::prelude::Element;
use leptoskit::prelude::Fragment;
use leptoskit::prelude::Get;
use leptoskit::prelude::Set;
use leptoskit::prelude::Show;
use leptoskit::prelude::View;
use leptoskit::query::MutateCallbacks;
use leptoskit::rpc::client::mutation_scope;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::ops::CloseAccount;
use crate::state::mutation;
use crate::state::remember;
use crate::theme;

fn can_close_account(confirmation: &str, pending: bool) -> bool {
	!pending && confirmation.trim() == "DELETE"
}

/// Appearance and account actions.
#[component]
pub fn Page() -> Element {
	let l10n = use_l10n();
	let notice = remember("settings.notice", String::new);
	let confirmation = remember("settings.confirmation", String::new);
	let confirm_open = remember("settings.confirm_open", || false);
	// Signing out empties the session query, so the app shows sign-in.
	let sign_out = mutation(
		"settings.sign_out",
		leptoskit::auth::client::sign_out_mutation(),
	);
	let sign_out_now = move || {
		sign_out.mutate_with(
			(),
			MutateCallbacks::new().on_error(move |_| {
				notice.set(l10n.settings_sign_out_failed().to_owned());
			}),
		);
	};
	let close = mutation(
		"settings.close",
		mutation_scope::<CloseAccount>()
			.with_on_success(move |_| {
				// The server ended every session; forget this one too.
				confirm_open.set(false);
				sign_out_now();
			})
			.with_on_error(move |_| {
				notice.set(l10n.settings_close_account_failed().to_owned());
			}),
	);

	// Track both inputs on the page even while Show's condition stays true.
	let closing = close.is_pending();
	let can_close = can_close_account(&confirmation.get(), closing);
	let sign_out_label = if sign_out.is_pending() {
		l10n.settings_signing_out()
	} else {
		l10n.settings_sign_out()
	};
	chrome::Page::builder()
		.children(
			Fragment::new()
				.with(chrome::Heading(
					l10n.settings_title(),
					Some(l10n.settings_subtitle().into()),
				))
				.with(
					View()
						.class(theme::STACK)
						.child(
							View()
								.class("gap-1")
								.child(chrome::Title(l10n.appearance_title()))
								.child(chrome::Muted(l10n.appearance_subtitle())),
						)
						.child(AppearanceChoices()),
				)
				.with(
					View()
						.class(theme::STACK)
						.child(chrome::Title(l10n.settings_account_title()))
						.child(chrome::Body(l10n.settings_sign_out_subtitle()))
						.child(
							chrome::Quiet::builder()
								.label(sign_out_label)
								.disabled(sign_out.is_pending())
								.on_press(sign_out_now)
								.seed(607)
								.build(),
						),
				)
				.with(chrome::Card(
					608,
					Fragment::new()
						.with(chrome::Title(l10n.settings_close_account_dialog_title()))
						.with(chrome::Body(l10n.settings_close_account_dialog_body()))
						.with(Show(
							move || !confirm_open.get(),
							move || {
								chrome::Quiet::builder()
									.label(l10n.settings_close_account())
									.on_press(move || {
										confirmation.set(String::new());
										confirm_open.set(true);
									})
									.seed(609)
									.build()
							},
						))
						.with(Show(
							move || confirm_open.get(),
							move || {
								let close_label = if closing {
									l10n.settings_closing_account()
								} else {
									l10n.settings_close_account_confirm()
								};
								View()
									.class(theme::STACK)
									.child(
										chrome::Field::builder()
											.label(l10n.settings_close_account_confirmation_label())
											.value(confirmation.get())
											.on_change(move |next| {
												confirmation.set(next.to_owned())
											})
											.seed(613)
											.build(),
									)
									.child(
										View()
											.class(theme::ROW)
											.child(
												chrome::Quiet::builder()
													.label(close_label)
													.disabled(!can_close)
													.on_press(move || {
														let phrase = confirmation.get();
														if !can_close_account(
															&phrase,
															close.is_pending(),
														) {
															return;
														}
														close.mutate(CloseAccount {
															confirmation: phrase,
														});
													})
													.seed(615)
													.build(),
											)
											.child(
												chrome::Quiet::builder()
													.label(l10n.dialog_cancel())
													.disabled(closing)
													.on_press(move || {
														if !close.is_pending() {
															confirmation.set(String::new());
															confirm_open.set(false);
														}
													})
													.seed(617)
													.build(),
											),
									)
							},
						)),
				))
				.with(Show(
					move || !notice.get().is_empty(),
					move || chrome::Body(notice.get()),
				)),
		)
		.build()
}

/// Match device, Light, or Dark. Every `dark:` class, Skribble's ink
/// included, follows the choice.
#[component]
fn AppearanceChoices() -> Element {
	let l10n = use_l10n();
	let chosen = leptoskit::appearance::get();
	let choices = [
		(
			Appearance::System,
			l10n.appearance_system(),
			l10n.appearance_system_subtitle(),
		),
		(
			Appearance::Light,
			l10n.appearance_light(),
			l10n.appearance_light_subtitle(),
		),
		(
			Appearance::Dark,
			l10n.appearance_dark(),
			l10n.appearance_dark_subtitle(),
		),
	];
	let current = choices
		.iter()
		.find(|(appearance, _, _)| *appearance == chosen)
		.map_or_else(String::new, |(_, _, about)| (*about).to_owned());
	let mut buttons = choices
		.into_iter()
		.enumerate()
		.map(|(index, (appearance, label, _))| {
			chrome::Choice::builder()
				.label(label)
				.selected(appearance == chosen)
				.seed(651 + index as i64 * 2)
				.on_press(move || leptoskit::appearance::set(appearance))
				.build()
		});
	let system = buttons.next();
	let modes = buttons.collect::<Vec<_>>();
	View()
		.class(theme::STACK)
		.child(
			View()
				.class(theme::ROW)
				.children(Fragment::new().with(system))
				.child(
					View()
						.class(theme::ROW)
						.children(Fragment::new().with(modes)),
				),
		)
		.child(chrome::Label(current))
}

#[cfg(test)]
mod tests {
	use super::can_close_account;

	#[test]
	fn closing_requires_the_exact_trimmed_phrase_and_an_idle_request() {
		for invalid in ["", " ", "DELET", "delete", "DELETE!"] {
			assert!(!can_close_account(invalid, false));
		}
		assert!(can_close_account(" DELETE ", false));
		assert!(!can_close_account("DELETE", true));
	}
}
