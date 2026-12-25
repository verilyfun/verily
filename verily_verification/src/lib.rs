//! Server-side verification for Verily.
//!
//! `verily_backend` mounts [`ops::Verification`]. The checks here are the ones
//! in `docs/verification.md`: evidence stays hash-pinned, device signatures
//! commit to the digest the server stored, live words come from the server
//! list, and a model verdict does not release a reward. Missing attestation
//! or configuration fails closed.
//!
//! Shared domain records come from [`verily_shared`]. Capture-only types such
//! as key storage stay in this crate.

pub mod abuse;
pub mod app_attest;
pub mod asn1;
pub mod binding;
pub mod capture;
pub mod cloud_verifier;
pub mod config;
pub mod cost;
pub mod council;
pub mod drafting;
pub mod evidence;
pub mod key_attestation;
pub mod local_check;
pub mod location;
pub mod model_input;
pub mod movement;
pub mod openrouter;
pub mod openrouter_http;
pub mod ops;
pub mod payout;
pub mod play_integrity;
pub mod reasons;
pub mod review;
pub mod signed_source_proof;
pub mod spoken;
pub mod storage;

pub use ops::Verification;
/// The rules for phone movements. The app checks a movement with them before
/// it sends one, and the server decides with them again.
pub use verily_shared::motion;

/// What a provider boundary answers with: Apple's and Google's services sit
/// behind small traits, so a test can stand in for the phone's platform.
pub type ProviderFuture<'a, T> =
	std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

#[cfg(test)]
mod coverage;
