//! The line on a page that says whether Verily emails somebody, the button under
//! it that changes that, and what somebody reads while they wait for a result.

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
use crate::ops::GetResultEmails;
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

/// Tells somebody who `waits` for a result that an email comes if it takes long.
/// It belongs right under what the page says about that wait, and it's nothing
/// until they're known to get one. Their setting isn't read for anybody else.
pub(crate) fn later_result(waits: bool) -> Option<&'static str> {
	let emails = waits.then(|| use_visit_query(GetResultEmails {}))?;
	(emails.data()? == EmailSetting::On).then(|| use_l10n().emails_later_result())
}

#[cfg(test)]
pub(crate) mod tests {
	use std::time::Duration;

	use leptoskit::native::NativeProps;
	use leptoskit::query::QueryClient;
	use leptoskit_testing::Finder;
	use leptoskit_testing::WidgetTester;

	use super::*;

	/// Checks that a page tells somebody that an email comes if they get one, right
	/// under `wait`, which is what it says about their wait. Without that they don't
	/// wait, and it doesn't ask for their setting either. `draw` makes the page with
	/// what `client` knows.
	pub(crate) fn assert_tells_who_waits(
		wait: Option<&str>,
		draw: impl Fn(&QueryClient) -> WidgetTester,
	) {
		let line = "If it takes a while, Verily emails you when there's news.";
		let scope = query_scope::<GetResultEmails>();
		let key = Args::new(GetResultEmails {});
		for known in [
			Some(EmailSetting::On),
			Some(EmailSetting::Off),
			Some(EmailSetting::Unavailable),
			None,
		] {
			crate::test_runtime::set_clock(1_800_000_000_000);
			let client = QueryClient::new();
			if let Some(known) = known {
				client.set_query_data(&scope, key.clone(), known);
			}
			let case = format!("{wait:?} with {known:?}");
			let mut ui = draw(&client);
			// Nothing answers in a test, so by then every try has failed.
			for failed in [false, true] {
				if failed {
					crate::test_runtime::advance(Duration::from_secs(60));
					ui.pump();
				}
				let lines = ui.find_all(&Finder::text(line));
				let told = wait.filter(|_| known == Some(EmailSetting::On));
				assert_eq!(lines.len(), usize::from(told.is_some()), "{case}");
				if known.is_none() {
					let asked = client.get_query_state(&scope, &key);
					assert_eq!(asked.is_some(), wait.is_some(), "{case}");
					let failures = asked.map_or(0, |asked| asked.meta.error_update_count);
					assert_eq!(failures > 0, failed && wait.is_some(), "{case}");
				}
				let Some(wait) = told else {
					continue;
				};
				let above = ui.find(&Finder::text(wait)).unwrap();
				let gap = lines[0].frame.y - above.frame.y - above.frame.height;
				assert!((0.0..20.0).contains(&gap), "{case}: {gap}");
				// It looks the same, and a screen reader takes it for the same.
				let same = NativeProps {
					text: above.props.text.clone(),
					..lines[0].props.clone()
				};
				assert_eq!(same, above.props, "{case}");
			}
			// It can also arrive once the page is there.
			if known.is_none() && wait.is_some() {
				client.set_query_data(&scope, key.clone(), EmailSetting::On);
				ui.pump();
				assert_eq!(ui.find_all(&Finder::text(line)).len(), 1, "{case}");
			}
		}
	}
}
