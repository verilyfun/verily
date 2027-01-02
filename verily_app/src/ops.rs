//! Typed operations the screens send to `verily_backend`.
//!
//! Use the app's own RPC client for both HTTP and live calls. It shares the
//! sign-in client's native bearer credentials or the browser's session cookie.
//! A named service would need its own credentials, even on the same host.
//! Only the server builds the bodies that call `verily_backend::serve`.
//!
//! Where `verily_rewards` already owns a wire name, the app's distinct contract
//! uses `verily.<name>`. The host maps older service URLs to these operations.

use crate::model::ActionCard;
use crate::model::ActionDetail;
use crate::model::ActionDraftSuggestion;
use crate::model::ActionFilter;
use crate::model::ActionMapPin;
use crate::model::ActionTemplateItem;
use crate::model::AgentConfirmation;
use crate::model::AgentRequestView;
use crate::model::AppAttestChallengeView;
use crate::model::AppAttestKeyRegistered;
use crate::model::AppLinkRedirect;
use crate::model::AppLinkView;
use crate::model::AppProofPhase;
use crate::model::AppealItem;
use crate::model::AppealProof;
use crate::model::AppealReceipt;
use crate::model::AttemptOpened;
use crate::model::AttemptOutcome;
use crate::model::AttemptRow;
use crate::model::AttestationReceipt;
use crate::model::CaptureWindow;
use crate::model::CreatorName;
use crate::model::DeviceCheckBitsView;
use crate::model::DraftInput;
use crate::model::DraftRow;
use crate::model::DraftSaved;
use crate::model::EmailSetting;
use crate::model::FundingPlanView;
use crate::model::MediaUploadConfirmed;
use crate::model::MediaUploadPlan;
use crate::model::ModerationCaseDetail;
use crate::model::ModerationCaseRow;
use crate::model::PayoutRow;
use crate::model::PhoneApproval;
use crate::model::PlaceCheck;
use crate::model::ProofNeed;
use crate::model::ProofReceipt;
use crate::model::PublishOutcome;
use crate::model::QrChallengeView;
use crate::model::ReportCategory;
use crate::model::ReviewDecision;
use crate::model::ReviewRow;
use crate::model::RewardClosePlan;
use crate::model::RewardEndPlan;
use crate::model::RewardEscrowView;
use crate::model::RewardPoolStatusView;
use crate::model::RewardSupport;
use crate::model::SpokenWord;
use crate::model::VerificationRequestAnswer;
use crate::model::VerificationRequestView;
use crate::model::VerilyAppAction;
use crate::model::VerilyAppConfirmation;
use crate::model::VerilyAppCreated;
use crate::model::VerilyAppDeliveryRow;
use crate::model::VerilyAppKeyRotated;
use crate::model::VerilyAppProofRequest;
use crate::model::VerilyAppRow;
use crate::model::VerilyAppSecretRotated;
use crate::model::WalletChallenge;
use crate::model::WalletLink;
use verily_shared::Zone;

/// Former service name retained for clients using the legacy URL prefix.
pub const BACKEND: &str = "verily-backend";

/// Live actions for the Do catalogue. Coordinates are an input to nearby
/// search. They are not part of [`ActionCard`].
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_available_actions(
	cx: &leptoskit::rpc::QueryCx,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> leptoskit::rpc::Result<Vec<ActionCard>> {
	verily_backend::serve::list_available_actions(cx, filter, latitude, longitude).await
}

/// Coarse pins for actions visible under the same filter as the Do list.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_action_map(
	cx: &leptoskit::rpc::QueryCx,
	filter: ActionFilter,
	latitude: Option<f64>,
	longitude: Option<f64>,
) -> leptoskit::rpc::Result<Vec<ActionMapPin>> {
	verily_backend::serve::list_action_map(cx, filter, latitude, longitude).await
}

/// One action, without precise coordinates.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_action(
	cx: &leptoskit::rpc::QueryCx,
	action_id: String,
) -> leptoskit::rpc::Result<ActionDetail> {
	verily_backend::serve::get_action(cx, action_id).await
}

/// Loads one of the creator's own actions into the editor.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_draft(
	cx: &leptoskit::rpc::QueryCx,
	action_id: String,
) -> leptoskit::rpc::Result<DraftInput> {
	verily_backend::serve::get_draft(cx, action_id).await
}

/// Twelve built-in starter templates creators can customize without AI keys.
#[leptoskit::rpc::query(name = "verily.list_templates", crate = "leptoskit::rpc")]
pub async fn list_templates(
	_cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<ActionTemplateItem>> {
	Ok(verily_backend::serve::list_templates())
}

/// When the clocks change in the time zone called `name`. A phone asks this
/// before anyone signs in, because it knows only its zone's name.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn time_zone(
	_cx: &leptoskit::rpc::QueryCx,
	name: String,
) -> leptoskit::rpc::Result<Zone> {
	verily_backend::serve::time_zone(&name)
}

/// Generates an editable draft suggestion from a creator's plain-language idea.
#[leptoskit::rpc::action(crate = "leptoskit::rpc")]
pub async fn draft_action_from_prompt(
	cx: &leptoskit::rpc::ActionCx,
	prompt: String,
) -> leptoskit::rpc::Result<ActionDraftSuggestion> {
	verily_backend::serve::draft_action_from_prompt(cx, prompt).await
}

/// The signed-in person's attempts.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_my_attempts(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<AttemptRow>> {
	verily_backend::serve::list_my_attempts(cx).await
}

/// The signed-in person's payouts.
#[leptoskit::rpc::query(name = "verily.list_my_payouts", crate = "leptoskit::rpc")]
pub async fn list_my_payouts(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<PayoutRow>> {
	verily_backend::serve::list_my_payouts(cx).await
}

/// The name other people see on the signed-in person's actions.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_creator_name(cx: &leptoskit::rpc::QueryCx) -> leptoskit::rpc::Result<CreatorName> {
	verily_backend::serve::get_creator_name(cx).await
}

/// Changes that name, also on the actions they already posted. The limit keeps
/// someone from posing as one person after another.
#[leptoskit::rpc::mutation(rate_limit = 10 / 1h, crate = "leptoskit::rpc")]
pub async fn set_creator_name(
	cx: &leptoskit::rpc::MutationCx,
	name: String,
) -> leptoskit::rpc::Result<CreatorName> {
	verily_backend::serve::set_creator_name(cx, name).await
}

/// Whether a payout destination is linked.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn wallet_status(cx: &leptoskit::rpc::QueryCx) -> leptoskit::rpc::Result<WalletLink> {
	verily_backend::serve::wallet_status(cx).await
}

/// The text a payout wallet signs. Signing does not move funds.
#[leptoskit::rpc::mutation(name = "verily.create_wallet_link_challenge", crate = "leptoskit::rpc")]
pub async fn create_wallet_link_challenge(
	cx: &leptoskit::rpc::MutationCx,
	wallet_address: String,
) -> leptoskit::rpc::Result<WalletChallenge> {
	verily_backend::serve::create_wallet_link_challenge(cx, wallet_address).await
}

/// Links a payout wallet after the stored challenge signature verifies.
/// Linking does not release a payout.
#[leptoskit::rpc::mutation(name = "verily.link_payout_wallet", crate = "leptoskit::rpc")]
pub async fn link_payout_wallet(
	cx: &leptoskit::rpc::MutationCx,
	wallet_address: String,
	signature: String,
) -> leptoskit::rpc::Result<WalletLink> {
	verily_backend::serve::link_payout_wallet(cx, wallet_address, signature).await
}

/// Proof a person still has to accept.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_review_queue(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<ReviewRow>> {
	verily_backend::serve::list_review_queue(cx).await
}

/// The creator's drafts and live actions.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_my_actions(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<DraftRow>> {
	verily_backend::serve::list_my_actions(cx).await
}

/// Pauses or resumes one of the creator's published actions.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn pause_action(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
	paused: bool,
) -> leptoskit::rpc::Result<DraftRow> {
	verily_backend::serve::pause_action(cx, action_id, paused).await
}

/// None for phone proof. App proof names the partner and supplies the
/// server's current decision only when a unique account link exists.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn app_proof_status(
	cx: &leptoskit::rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> leptoskit::rpc::Result<Option<(String, AppProofPhase)>> {
	verily_backend::serve::app_proof_status(cx, attempt_id, requirement_id).await
}

/// Asks the linked app for a decision. The participant supplies no verdict.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn request_app_verification(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	reference: Option<String>,
) -> leptoskit::rpc::Result<()> {
	verily_backend::serve::request_app_verification(cx, attempt_id, requirement_id, reference).await
}

/// The code this person gives the App that confirms the proof, so that it
/// knows who they are. The App gets nothing else.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn app_link_code(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
) -> leptoskit::rpc::Result<String> {
	verily_backend::serve::app_link_code(cx, attempt_id, requirement_id).await
}

/// What one step of the person's own attempt asks for.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_proof_step(
	cx: &leptoskit::rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> leptoskit::rpc::Result<ProofNeed> {
	verily_backend::serve::get_proof_step(cx, attempt_id, requirement_id).await
}

/// The spoken word for this window, from the server's list, if the proof asks
/// for one.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn issue_spoken_challenge(
	cx: &leptoskit::rpc::QueryCx,
	attempt_id: String,
	requirement_id: String,
) -> leptoskit::rpc::Result<Option<SpokenWord>> {
	verily_backend::serve::issue_spoken_challenge(cx, attempt_id, requirement_id).await
}

/// Opens an attempt. The capture screen uses the returned ids.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn begin_attempt(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
) -> leptoskit::rpc::Result<AttemptOpened> {
	verily_backend::serve::begin_attempt(cx, action_id).await
}

/// Starts the capture window. The plugin opens only after this returns.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn begin_capture(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
) -> leptoskit::rpc::Result<CaptureWindow> {
	verily_backend::serve::begin_capture(cx, attempt_id, requirement_id).await
}

/// Reserves a short-lived private media upload URL for this capture window.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn request_media_upload(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	mime_type: String,
	byte_length: i64,
) -> leptoskit::rpc::Result<MediaUploadPlan> {
	verily_backend::serve::request_media_upload(
		cx,
		attempt_id,
		requirement_id,
		mime_type,
		byte_length,
	)
	.await
}

/// Confirms an uploaded immutable storage version and seals its SHA-256 digest.
#[leptoskit::rpc::action(crate = "leptoskit::rpc")]
pub async fn confirm_media_upload(
	cx: &leptoskit::rpc::ActionCx,
	reservation_id: String,
	version_id: String,
	expected_sha256_hex: String,
) -> leptoskit::rpc::Result<MediaUploadConfirmed> {
	verily_backend::serve::confirm_media_upload(cx, reservation_id, version_id, expected_sha256_hex)
		.await
}

/// Submits the digest of the live capture. The original stays on the phone
/// until the shell plugin has handed it to the server's upload for this window.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_live_proof(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	digest_hex: String,
) -> leptoskit::rpc::Result<ProofReceipt> {
	verily_backend::serve::submit_live_proof(cx, attempt_id, requirement_id, digest_hex).await
}

/// Binds a confirmed media upload reservation to an open capture window.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_media_proof(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	reservation_id: String,
) -> leptoskit::rpc::Result<ProofReceipt> {
	verily_backend::serve::submit_media_proof(cx, attempt_id, requirement_id, reservation_id).await
}

/// Evaluates a canonical device motion trace deterministically on the server.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_motion_proof(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	trace_json: String,
) -> leptoskit::rpc::Result<ProofReceipt> {
	verily_backend::serve::submit_motion_proof(cx, attempt_id, requirement_id, trace_json).await
}

/// Evaluates a live device location fix against the action's geofence and travel rules.
#[allow(clippy::too_many_arguments)]
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_location_proof(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	latitude: f64,
	longitude: f64,
	accuracy_meters: f64,
	captured_at_ms: i64,
	is_mock: bool,
) -> leptoskit::rpc::Result<PlaceCheck> {
	verily_backend::serve::submit_location_proof(
		cx,
		attempt_id,
		requirement_id,
		latitude,
		longitude,
		accuracy_meters,
		captured_at_ms,
		is_mock,
	)
	.await
}

/// Redeems a rotating creator-issued venue QR challenge once.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_qr_proof(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	code: String,
) -> leptoskit::rpc::Result<ProofReceipt> {
	verily_backend::serve::submit_qr_proof(cx, attempt_id, requirement_id, code).await
}

/// Issues a rotating venue QR code for the action's creator.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn create_qr_challenge(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
	ttl_seconds: Option<i64>,
) -> leptoskit::rpc::Result<QrChallengeView> {
	verily_backend::serve::create_qr_challenge(cx, action_id, ttl_seconds).await
}

/// Checks the pinned window for unsigned development proof. Never raises provenance.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_attestation(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	challenge: String,
	digest_hex: String,
) -> leptoskit::rpc::Result<AttestationReceipt> {
	verily_backend::serve::submit_attestation(cx, attempt_id, requirement_id, challenge, digest_hex)
		.await
}

/// Verifies Android Key Attestation / Play Integrity or iOS App Attest assertion.
///
/// On Android `manifest_b64` and `signature_b64` carry the canonical capture
/// manifest and the window key's IEEE P1363 signature over it. iOS sends its
/// assertion in `payload_b64` and leaves both unset; `device_check_token` is
/// the fresh DeviceCheck token (base64) that assertion also signed.
#[allow(clippy::too_many_arguments)]
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_device_attestation(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	requirement_id: String,
	challenge: String,
	digest_hex: String,
	platform: String,
	payload_b64: String,
	manifest_b64: Option<String>,
	signature_b64: Option<String>,
	key_id_b64: Option<String>,
	integrity_token: Option<String>,
	device_check_token: Option<String>,
) -> leptoskit::rpc::Result<AttestationReceipt> {
	verily_backend::serve::submit_device_attestation(
		cx,
		attempt_id,
		requirement_id,
		challenge,
		digest_hex,
		platform,
		payload_b64,
		manifest_b64,
		signature_b64,
		key_id_b64,
		integrity_token,
		device_check_token,
	)
	.await
}

/// Begins Apple App Attest hardware key registration for an iPhone.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn begin_app_attest_registration(
	cx: &leptoskit::rpc::MutationCx,
) -> leptoskit::rpc::Result<AppAttestChallengeView> {
	verily_backend::serve::begin_app_attest_registration(cx).await
}

/// Verifies and registers an Apple App Attest hardware key.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn register_app_attest_key(
	cx: &leptoskit::rpc::MutationCx,
	challenge_id: String,
	key_id_b64: String,
	attestation_object_b64: String,
) -> leptoskit::rpc::Result<AppAttestKeyRegistered> {
	verily_backend::serve::register_app_attest_key(
		cx,
		challenge_id,
		key_id_b64,
		attestation_object_b64,
	)
	.await
}

/// Operator query of an iPhone's Apple DeviceCheck bits.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn query_device_check(
	cx: &leptoskit::rpc::MutationCx,
	device_token: String,
) -> leptoskit::rpc::Result<DeviceCheckBitsView> {
	verily_backend::serve::query_device_check(cx, device_token).await
}

/// Operator mutation of an iPhone's Apple DeviceCheck bits.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn update_device_check(
	cx: &leptoskit::rpc::MutationCx,
	device_token: String,
	banned: bool,
	review_required: bool,
	note: String,
) -> leptoskit::rpc::Result<DeviceCheckBitsView> {
	verily_backend::serve::update_device_check(cx, device_token, banned, review_required, note)
		.await
}

/// Asks the server to verify the attempt.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn complete_attempt(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
) -> leptoskit::rpc::Result<AttemptOutcome> {
	verily_backend::serve::complete_attempt(cx, attempt_id).await
}

/// Saves a draft. Funding is not implied.
///
/// `new_id` is the id that the form chose for the draft its first save makes,
/// so that sending that save again can't make another.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn save_action(
	cx: &leptoskit::rpc::MutationCx,
	draft: DraftInput,
	new_id: Option<String>,
) -> leptoskit::rpc::Result<DraftSaved> {
	verily_backend::serve::save_action(cx, draft, new_id).await
}

/// Publishes only when `verily_backend` has verified the escrow from chain state.
///
/// Refused as `revisionConflict` when the draft isn't the `revision` the creator
/// saw, and as `poolEnded` when they confirmed it `with_reward` and that has
/// ended since. A draft that has closed is refused too, as `draftClosed` when it
/// has no reward.
#[leptoskit::rpc::mutation(name = "verily.publish_action", crate = "leptoskit::rpc")]
pub async fn publish_action(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
	revision: i64,
	with_reward: bool,
) -> leptoskit::rpc::Result<PublishOutcome> {
	verily_backend::serve::publish_action(cx, action_id, revision, with_reward).await
}

/// Reads the creator's reward pool summary for an action.
#[leptoskit::rpc::query(name = "verily.get_reward_pool", crate = "leptoskit::rpc")]
pub async fn get_reward_pool(
	cx: &leptoskit::rpc::QueryCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardPoolStatusView> {
	verily_backend::serve::get_reward_pool(cx, action_id).await
}

/// Prepares the unsigned Solana escrow funding transaction for the creator's wallet.
///
/// Refused as `revisionConflict` when the draft isn't the `revision` whose terms
/// the creator saw, as `appUnavailable` when its App can't confirm it, as
/// `escrowExists` when there is an escrow to check instead, and as
/// `fundingPending` while another wallet's transaction could still open one.
#[leptoskit::rpc::mutation(name = "verily.prepare_reward_funding", crate = "leptoskit::rpc")]
pub async fn prepare_reward_funding(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
	creator_wallet: String,
	revision: i64,
) -> leptoskit::rpc::Result<FundingPlanView> {
	verily_backend::serve::prepare_reward_funding(cx, action_id, creator_wallet, revision).await
}

/// Checks the chain for the reward's escrow. It needs no signature, and can be
/// asked again until the pool is funded.
///
/// `funding_signature` is kept for the records and decides nothing. It's empty
/// when the wallet gave none, or when nobody has just signed.
#[leptoskit::rpc::mutation(name = "verily.confirm_reward_funding", crate = "leptoskit::rpc")]
pub async fn confirm_reward_funding(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
	funding_signature: String,
) -> leptoskit::rpc::Result<RewardPoolStatusView> {
	verily_backend::serve::confirm_reward_funding(cx, action_id, funding_signature).await
}

/// Ends a creator's funded reward early and returns the transaction their wallet signs.
#[leptoskit::rpc::mutation(name = "verily.end_reward_early", crate = "leptoskit::rpc")]
pub async fn end_reward_early(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardEndPlan> {
	verily_backend::serve::end_reward_early(cx, action_id).await
}

/// Returns the transaction that ends a draft's escrow that doesn't match its reward.
///
/// It has a name of its own, so that a server that doesn't know it ends nothing.
/// `end_reward_early` with one more argument would end a funded reward there.
#[leptoskit::rpc::mutation(name = "verily.end_mismatched_escrow", crate = "leptoskit::rpc")]
pub async fn end_mismatched_escrow(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardEndPlan> {
	verily_backend::serve::end_mismatched_escrow(cx, action_id).await
}

/// Says whether rewards work on this server, and whether their money is real.
#[leptoskit::rpc::query(name = "verily.get_reward_support", crate = "leptoskit::rpc")]
pub async fn get_reward_support(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<RewardSupport> {
	verily_backend::serve::get_reward_support(cx).await
}

/// Reads what the creator's escrow holds and what they can do about it now.
#[leptoskit::rpc::query(name = "verily.get_reward_escrow", crate = "leptoskit::rpc")]
pub async fn get_reward_escrow(
	cx: &leptoskit::rpc::QueryCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardEscrowView> {
	verily_backend::serve::get_reward_escrow(cx, action_id).await
}

/// Returns the transaction that gives a creator back what is left in their escrow.
#[leptoskit::rpc::mutation(name = "verily.prepare_reward_close", crate = "leptoskit::rpc")]
pub async fn prepare_reward_close(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardClosePlan> {
	verily_backend::serve::prepare_reward_close(cx, action_id).await
}

/// Records a closed escrow, once the finalized chain shows it is gone.
#[leptoskit::rpc::mutation(name = "verily.confirm_reward_close", crate = "leptoskit::rpc")]
pub async fn confirm_reward_close(
	cx: &leptoskit::rpc::MutationCx,
	action_id: String,
) -> leptoskit::rpc::Result<RewardPoolStatusView> {
	verily_backend::serve::confirm_reward_close(cx, action_id).await
}

/// A person's accept or reject. A model verdict is not this call.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn review_attempt(
	cx: &leptoskit::rpc::MutationCx,
	review_id: String,
	accept: bool,
	note: String,
) -> leptoskit::rpc::Result<ReviewDecision> {
	verily_backend::serve::review_attempt(cx, review_id, accept, note).await
}

/// Asks for another look at an attempt.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn submit_appeal(
	cx: &leptoskit::rpc::MutationCx,
	attempt_id: String,
	reason: String,
) -> leptoskit::rpc::Result<AppealReceipt> {
	verily_backend::serve::submit_appeal(cx, attempt_id, reason).await
}

/// Lists the signed-in participant's appeals.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_my_appeals(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<AppealItem>> {
	verily_backend::serve::list_my_appeals(cx).await
}

/// Lists open appeals awaiting a reviewer decision, the oldest first, or those
/// that follow the one named `after`.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_review_appeals(
	cx: &leptoskit::rpc::QueryCx,
	after: Option<String>,
) -> leptoskit::rpc::Result<Vec<AppealItem>> {
	verily_backend::serve::list_review_appeals(cx, after).await
}

/// How many open appeals wait for the signed-in account's answer.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn count_waiting_appeals(cx: &leptoskit::rpc::QueryCx) -> leptoskit::rpc::Result<u32> {
	verily_backend::serve::count_waiting_appeals(cx).await
}

/// Whether the signed-in account gets an email when appeals wait for its answer.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_appeal_emails(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<EmailSetting> {
	verily_backend::serve::get_appeal_emails(cx).await
}

/// Turns those emails on or off for the signed-in account.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn set_appeal_emails(
	cx: &leptoskit::rpc::MutationCx,
	on: bool,
) -> leptoskit::rpc::Result<EmailSetting> {
	verily_backend::serve::set_appeal_emails(cx, on).await
}

/// Whether the signed-in account gets an email when a result comes later, and
/// before a reward that waits for a wallet ends.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_result_emails(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<EmailSetting> {
	verily_backend::serve::get_result_emails(cx).await
}

/// Turns those emails on or off for the signed-in account.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn set_result_emails(
	cx: &leptoskit::rpc::MutationCx,
	on: bool,
) -> leptoskit::rpc::Result<EmailSetting> {
	verily_backend::serve::set_result_emails(cx, on).await
}

/// The rejected proof of an open appeal, for whoever may decide it.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_appeal_proof(
	cx: &leptoskit::rpc::QueryCx,
	appeal_id: String,
) -> leptoskit::rpc::Result<Vec<AppealProof>> {
	verily_backend::serve::get_appeal_proof(cx, appeal_id).await
}

/// Resolves an open appeal (`overturn = true` verifies the attempt).
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn resolve_appeal(
	cx: &leptoskit::rpc::MutationCx,
	appeal_id: String,
	overturn: bool,
	note: String,
) -> leptoskit::rpc::Result<AppealItem> {
	verily_backend::serve::resolve_appeal(cx, appeal_id, overturn, note).await
}

/// Reports an action, attempt, account, or app for moderation review.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn report_content(
	cx: &leptoskit::rpc::MutationCx,
	target_kind: String,
	target_id: String,
	category: ReportCategory,
	details: String,
) -> leptoskit::rpc::Result<ModerationCaseRow> {
	verily_backend::serve::report_content(cx, target_kind, target_id, category, details).await
}

/// Whether the signed-in account decides proof and reports.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn can_review(cx: &leptoskit::rpc::QueryCx) -> leptoskit::rpc::Result<bool> {
	verily_backend::serve::can_review(cx).await
}

/// Lists moderation cases the signed-in account reported or must answer for, or
/// only those that keep the one thing of theirs named in `about` out of use.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_my_moderation_cases(
	cx: &leptoskit::rpc::QueryCx,
	about: Option<String>,
) -> leptoskit::rpc::Result<Vec<ModerationCaseRow>> {
	verily_backend::serve::list_my_moderation_cases(cx, about).await
}

/// Lists open moderation cases for reviewers/moderators.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_moderation_queue(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<ModerationCaseRow>> {
	verily_backend::serve::list_moderation_queue(cx).await
}

/// One moderation case with its audit trail, for reviewers only.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_moderation_case(
	cx: &leptoskit::rpc::QueryCx,
	case_id: String,
) -> leptoskit::rpc::Result<ModerationCaseDetail> {
	verily_backend::serve::get_moderation_case(cx, case_id).await
}

/// Applies a moderation decision (`under_review`, `held`, `cleared`, `removed`)
/// to a case that still has the status the reviewer saw.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn review_moderation_case(
	cx: &leptoskit::rpc::MutationCx,
	case_id: String,
	seen_status: String,
	new_status: String,
	note: String,
) -> leptoskit::rpc::Result<ModerationCaseRow> {
	verily_backend::serve::review_moderation_case(cx, case_id, seen_status, new_status, note).await
}

/// Appeals a moderation hold or removal.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn appeal_moderation(
	cx: &leptoskit::rpc::MutationCx,
	case_id: String,
	reason: String,
) -> leptoskit::rpc::Result<ModerationCaseRow> {
	verily_backend::serve::appeal_moderation(cx, case_id, reason).await
}

/// Lists partner apps owned by the signed-in creator.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_my_apps(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<VerilyAppRow>> {
	verily_backend::serve::list_my_apps(cx).await
}

/// Registers a new partner Verily App and returns its one-time API key.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn create_app(
	cx: &leptoskit::rpc::MutationCx,
	name: String,
	slug: String,
	webhook_url: Option<String>,
) -> leptoskit::rpc::Result<VerilyAppCreated> {
	verily_backend::serve::create_app(cx, name, slug, webhook_url).await
}

/// Updates a live app's settings. Sending `active: false` permanently revokes it.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn update_app(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
	name: String,
	webhook_url: Option<String>,
	active: bool,
) -> leptoskit::rpc::Result<VerilyAppRow> {
	verily_backend::serve::update_app(cx, app_id, name, webhook_url, active).await
}

/// Rotates a partner app's API key.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn rotate_app_key(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
) -> leptoskit::rpc::Result<VerilyAppKeyRotated> {
	verily_backend::serve::rotate_app_key(cx, app_id).await
}

/// Revokes a partner app API key.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn revoke_app_key(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
	key_id: String,
) -> leptoskit::rpc::Result<bool> {
	verily_backend::serve::revoke_app_key(cx, app_id, key_id).await
}

/// Replaces the signing secret immediately and returns it once.
///
/// Refused as `secretChanged` when the App's secret isn't the `seen_version`
/// that the page showed.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn rotate_app_webhook_secret(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
	seen_version: Option<i64>,
) -> leptoskit::rpc::Result<VerilyAppSecretRotated> {
	verily_backend::serve::rotate_app_webhook_secret(cx, app_id, seen_version).await
}

/// Sends one signed test event to an app's saved webhook address, and returns
/// the id of its delivery.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn send_webhook_test(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
) -> leptoskit::rpc::Result<String> {
	verily_backend::serve::send_webhook_test(cx, app_id).await
}

/// Removes an exact return address and its outstanding grants.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn remove_app_redirect_uri(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
	uri: String,
) -> leptoskit::rpc::Result<bool> {
	verily_backend::serve::remove_app_redirect_uri(cx, app_id, uri).await
}

/// Adds an allowlisted deep-link redirect URI to a partner app.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn add_app_redirect_uri(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
	uri: String,
) -> leptoskit::rpc::Result<VerilyAppRow> {
	verily_backend::serve::add_app_redirect_uri(cx, app_id, uri).await
}

/// Lists recent webhook deliveries for a partner app.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_app_deliveries(
	cx: &leptoskit::rpc::QueryCx,
	app_id: String,
) -> leptoskit::rpc::Result<Vec<VerilyAppDeliveryRow>> {
	verily_backend::serve::list_app_deliveries(cx, app_id).await
}

/// Lists the caller's newest actions that their partner app confirms.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_app_actions(
	cx: &leptoskit::rpc::QueryCx,
	app_id: String,
) -> leptoskit::rpc::Result<Vec<VerilyAppAction>> {
	verily_backend::serve::list_app_actions(cx, app_id).await
}

/// Lists what became of the newest confirmations that a partner app sent.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_app_confirmations(
	cx: &leptoskit::rpc::QueryCx,
	app_id: String,
) -> leptoskit::rpc::Result<Vec<VerilyAppConfirmation>> {
	verily_backend::serve::list_app_confirmations(cx, app_id).await
}

/// Lists the newest proofs that a partner app asked for, each with what its receipt
/// says now.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_app_proof_requests(
	cx: &leptoskit::rpc::QueryCx,
	app_id: String,
) -> leptoskit::rpc::Result<Vec<VerilyAppProofRequest>> {
	verily_backend::serve::list_app_proof_requests(cx, app_id).await
}

/// Previews an account link without creating a code or a connection.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn describe_app_link(
	cx: &leptoskit::rpc::QueryCx,
	app: String,
	redirect_uri: String,
	state: Option<String>,
) -> leptoskit::rpc::Result<AppLinkView> {
	verily_backend::serve::describe_app_link(cx, app, redirect_uri, state).await
}

/// Rechecks the displayed destination and returns the explicit decision.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn decide_app_link(
	cx: &leptoskit::rpc::MutationCx,
	request: AppLinkView,
	approve: bool,
) -> leptoskit::rpc::Result<AppLinkRedirect> {
	verily_backend::serve::decide_app_link(cx, request, approve).await
}

/// Revokes a user's linked partner app connection.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn revoke_app_link(
	cx: &leptoskit::rpc::MutationCx,
	app_id: String,
) -> leptoskit::rpc::Result<bool> {
	verily_backend::serve::revoke_app_link(cx, app_id).await
}

/// Loads a partner's verification request for `/r/:request`.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_verification_request(
	cx: &leptoskit::rpc::QueryCx,
	request_id: String,
) -> leptoskit::rpc::Result<VerificationRequestView> {
	verily_backend::serve::get_verification_request(cx, request_id).await
}

/// Accepts an open request for the signed-in person.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn accept_verification_request(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
) -> leptoskit::rpc::Result<VerificationRequestView> {
	verily_backend::serve::accept_verification_request(cx, request_id).await
}

/// Turns a request down, and gives the way back to the App.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn decline_verification_request(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
) -> leptoskit::rpc::Result<VerificationRequestAnswer> {
	verily_backend::serve::decline_verification_request(cx, request_id).await
}

/// Gives the way back to the App with a one-time receipt code.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn finish_verification_request(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
) -> leptoskit::rpc::Result<VerificationRequestAnswer> {
	verily_backend::serve::finish_verification_request(cx, request_id).await
}

/// Ends the session. The shell owns the sign-in UI; this is the signed-in person's action.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn sign_out(cx: &leptoskit::rpc::MutationCx) -> leptoskit::rpc::Result<()> {
	verily_backend::serve::sign_out(cx).await
}

/// Closes the account after the person confirms with the phrase the screen asked for.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn close_account(
	cx: &leptoskit::rpc::MutationCx,
	confirmation: String,
) -> leptoskit::rpc::Result<()> {
	verily_backend::serve::close_account(cx, confirmation).await
}

/// Changes the person's agents prepared, waiting ones first.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn list_agent_requests(
	cx: &leptoskit::rpc::QueryCx,
) -> leptoskit::rpc::Result<Vec<AgentRequestView>> {
	verily_backend::serve::list_agent_requests(cx).await
}

/// One change an agent prepared for the signed-in person.
#[leptoskit::rpc::query(crate = "leptoskit::rpc")]
pub async fn get_agent_request(
	cx: &leptoskit::rpc::QueryCx,
	request_id: String,
) -> leptoskit::rpc::Result<AgentRequestView> {
	verily_backend::serve::get_agent_request(cx, request_id).await
}

/// Issues the challenge this phone signs to confirm a request.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn begin_agent_confirmation(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
) -> leptoskit::rpc::Result<AgentConfirmation> {
	verily_backend::serve::begin_agent_confirmation(cx, request_id).await
}

/// Makes the change, only with proof from the person's own phone.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn confirm_agent_request(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
	challenge: String,
	approval: PhoneApproval,
) -> leptoskit::rpc::Result<AgentRequestView> {
	verily_backend::serve::confirm_agent_request(cx, request_id, challenge, approval).await
}

/// Turns a request down. Nothing changes.
#[leptoskit::rpc::mutation(crate = "leptoskit::rpc")]
pub async fn decline_agent_request(
	cx: &leptoskit::rpc::MutationCx,
	request_id: String,
) -> leptoskit::rpc::Result<AgentRequestView> {
	verily_backend::serve::decline_agent_request(cx, request_id).await
}
