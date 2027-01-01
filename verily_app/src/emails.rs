//! The line on a page that says whether Verily emails somebody, and the button
//! under it that changes that.

use leptoskit::native::Role as AriaRole;
use leptoskit::prelude::Element;
use leptoskit::prelude::View;
use leptoskit::prelude::remember_keyed;
use leptoskit::query::MutationScope;
use leptoskit::query::QueryData;
use leptoskit::query::QueryFilter;
use leptoskit::rpc::FnError;
use leptoskit::rpc::Operation;
use leptoskit::rpc::client::Args;

use crate::chrome;
use crate::l10n::use_l10n;
use crate::model::EmailSetting;
use crate::state::mutation;
use crate::state::query_scope;
use crate::state::use_visit_query;
use crate::theme;

/// Says `on` or `off`, whichever `get` reads, and offers to `change` it. It's
/// nothing while that isn't known, and where Verily can't email them. `key` tells
/// one kind of email from another.
pub(crate) fn setting<Q, S>(
	key: &str,
	get: Q,
	save: MutationScope<S, EmailSetting, FnError>,
	change: fn(bool) -> S,
	on: &'static str,
	off: &'static str,
) -> Option<Element>
where
	Q: Operation<Output = EmailSetting>,
	S: QueryData,
{
	let l10n = use_l10n();
	let asked = Args::new(get.clone());
	let query = use_visit_query(get);
	let save = mutation(
		key,
		save.with_on_success(move |args| {
			let emails = query_scope::<Q>();
			// A read that began before the save can still bring the old answer.
			args.client
				.cancel_queries(QueryFilter::key(&emails, &asked));
			args.client
				.set_query_data(&emails, asked.clone(), args.data);
		}),
	);
	// A failure is over with the visit.
	remember_keyed(key, || {
		if save.is_error() {
			save.reset();
		}
	});
	let (says, label, is_on) = match query.data()? {
		EmailSetting::On => (on, l10n.emails_stop(), true),
		EmailSetting::Off => (off, l10n.emails_start(), false),
		EmailSetting::Unavailable => return None,
	};
	let button = if save.is_pending() {
		chrome::Waiting(l10n.saving(), false)
	} else {
		chrome::Quiet::builder()
			.label(label)
			.on_press(move || {
				if !save.is_pending() {
					save.mutate(change(!is_on));
				}
			})
			.seed(613)
			.build()
	};
	let failed = save
		.is_error()
		.then(|| chrome::Body(l10n.emails_save_failed()).role(AriaRole::Alert));
	Some(
		View()
			.class(theme::STACK)
			.child(chrome::Muted(says))
			// The button stays in its place, so it keeps the focus.
			.child(button)
			.children(failed),
	)
}
