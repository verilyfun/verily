//! Evidence object storage backends: Backblaze B2 (S3v4) and local dev store.
//!
//! Evidence originals are private, hash-pinned to an immutable storage version,
//! and never modified. Derived renditions may be watermarked; originals never.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use crate::evidence::Inspection;
use crate::evidence::MAX_BYTES;
use crate::evidence::SIGNATURE_BYTES;
use crate::evidence::container_types;

type HmacSha256 = Hmac<Sha256>;
/// How many times a delete lists an object's versions before it gives up. A
/// list holds up to 1,000.
const MAX_DELETE_ROUNDS: usize = 10;

/// Storage configuration loaded from Monosecret-resolved environment variables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageConfig {
	Local {
		root: PathBuf,
		public_origin: String,
	},
	BackblazeB2 {
		bucket: String,
		region: String,
		endpoint: String,
		access_key_id: String,
		secret_access_key: String,
	},
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedUpload {
	pub object_key: String,
	pub upload_url: String,
	pub headers: BTreeMap<String, String>,
	pub expires_at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedRead {
	pub url: String,
	pub expires_at: DateTime<Utc>,
}

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
	#[error("invalid storage configuration: {0}")]
	Config(&'static str),
	#[error("invalid object key or version")]
	InvalidKey,
	#[error("evidence object version not found")]
	NotFound,
	#[error("storage transport error: {0}")]
	Transport(String),
	#[error("storage I/O error: {0}")]
	Io(#[from] std::io::Error),
}

impl StorageConfig {
	/// Parse storage configuration from environment pairs.
	///
	/// Defaults to local filesystem storage in development when `VERILY_EVIDENCE_STORAGE_MODE`
	/// is unset or `"local"`, and fails closed when `"b2"` / `"backblaze"` is selected with
	/// missing credentials or insecure endpoints.
	pub fn from_env<'a, I>(
		vars: I,
		default_local_dir: impl Into<PathBuf>,
	) -> Result<Self, StorageError>
	where
		I: IntoIterator<Item = (&'a str, &'a str)>,
	{
		let map: BTreeMap<&str, &str> = vars.into_iter().collect();
		let mode = map
			.get("VERILY_EVIDENCE_STORAGE_MODE")
			.copied()
			.unwrap_or("local")
			.trim()
			.to_ascii_lowercase();
		match mode.as_str() {
			"" | "local" => {
				let root = map
					.get("VERILY_LOCAL_EVIDENCE_DIR")
					.copied()
					.map(str::trim)
					.filter(|s| !s.is_empty())
					.map_or_else(|| default_local_dir.into(), PathBuf::from);
				let public_origin = map
					.get("VERILY_API_ORIGIN")
					.copied()
					.map(str::trim)
					.filter(|s| !s.is_empty())
					.unwrap_or("http://127.0.0.1:8184")
					.trim_end_matches('/')
					.to_owned();
				Ok(Self::Local {
					root,
					public_origin,
				})
			}
			"b2" | "backblaze" | "s3" => {
				let get_req = |k: &str| -> Result<String, StorageError> {
					map.get(k)
						.copied()
						.map(str::trim)
						.filter(|s| !s.is_empty())
						.map(str::to_owned)
						.ok_or(StorageError::Config("missing Backblaze B2 configuration"))
				};
				let bucket = get_req("VERILY_B2_BUCKET")?;
				let region = get_req("VERILY_B2_REGION")?;
				let endpoint = get_req("VERILY_B2_ENDPOINT")?;
				if !endpoint.starts_with("https://") {
					return Err(StorageError::Config("B2 endpoint must use https://"));
				}
				let access_key_id = get_req("VERILY_B2_KEY_ID")?;
				let secret_access_key = get_req("VERILY_B2_APPLICATION_KEY")?;
				Ok(Self::BackblazeB2 {
					bucket,
					region,
					endpoint: endpoint.trim_end_matches('/').to_owned(),
					access_key_id,
					secret_access_key,
				})
			}
			_ => Err(StorageError::Config("unknown VERILY_EVIDENCE_STORAGE_MODE")),
		}
	}
}

/// Active immutable evidence storage backend.
#[derive(Debug, Clone)]
pub enum EvidenceStore {
	Local(LocalEvidenceStorage),
	BackblazeB2(BackblazeB2Storage),
}

impl EvidenceStore {
	#[must_use]
	pub fn from_config(config: StorageConfig) -> Self {
		match config {
			StorageConfig::Local {
				root,
				public_origin,
			} => Self::Local(LocalEvidenceStorage::new(root, public_origin)),
			StorageConfig::BackblazeB2 {
				bucket,
				region,
				endpoint,
				access_key_id,
				secret_access_key,
			} => Self::BackblazeB2(BackblazeB2Storage {
				bucket,
				region,
				endpoint,
				access_key_id,
				secret_access_key,
				http: b2_client(B2_SILENCE),
			}),
		}
	}

	/// A URL that takes one file of exactly this type and size.
	pub fn presign_put(
		&self,
		object_key: &str,
		mime_type: &str,
		byte_length: u64,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedUpload, StorageError> {
		validate_object_key(object_key)?;
		match self {
			// The local route checks the size against the reservation.
			Self::Local(local) => local.presign_put(object_key, mime_type, now, ttl_seconds),
			Self::BackblazeB2(b2) => {
				b2.presign_put(object_key, mime_type, byte_length, now, ttl_seconds)
			}
		}
	}

	pub fn presign_get_version(
		&self,
		object_key: &str,
		version_id: &str,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedRead, StorageError> {
		validate_object_key(object_key)?;
		validate_version_id(version_id)?;
		match self {
			Self::Local(local) => {
				local.presign_get_version(object_key, version_id, now, ttl_seconds)
			}
			Self::BackblazeB2(b2) => {
				b2.presign_get_version(object_key, version_id, now, ttl_seconds)
			}
		}
	}

	pub async fn inspect_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<Inspection, StorageError> {
		validate_object_key(object_key)?;
		validate_version_id(version_id)?;
		match self {
			Self::Local(local) => local.inspect_version(object_key, version_id),
			Self::BackblazeB2(b2) => b2.inspect_version(object_key, version_id).await,
		}
	}

	/// Read immutable original bytes and content type for a pinned storage version
	/// (bounded to the largest accepted upload so background workers cannot OOM).
	pub async fn read_version_bytes(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(Vec<u8>, String), StorageError> {
		validate_object_key(object_key)?;
		validate_version_id(version_id)?;
		match self {
			Self::Local(local) => {
				let (bytes, mime) = local.read_bytes(object_key, version_id)?;
				if bytes.len() as u64 > MAX_BYTES {
					return Err(too_large());
				}
				Ok((bytes, mime))
			}
			Self::BackblazeB2(b2) => b2.read_version_bytes(object_key, version_id).await,
		}
	}

	pub async fn delete_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(), StorageError> {
		validate_object_key(object_key)?;
		validate_version_id(version_id)?;
		match self {
			Self::Local(local) => local.delete_version(object_key, version_id),
			Self::BackblazeB2(b2) => b2.delete_version(object_key, version_id).await,
		}
	}

	/// Permanently delete every version stored at `object_key`, for a recording
	/// that never became proof. One URL can store several versions.
	pub async fn delete_object(&self, object_key: &str) -> Result<(), StorageError> {
		validate_object_key(object_key)?;
		match self {
			Self::Local(local) => local.delete_object(object_key),
			Self::BackblazeB2(b2) => b2.delete_object(object_key).await,
		}
	}

	/// Verify that a production B2 bucket is reachable and configured privately.
	pub async fn production_preflight(&self) -> Result<(), StorageError> {
		match self {
			Self::Local(_) => Err(StorageError::Config(
				"local evidence storage cannot be used in production",
			)),
			Self::BackblazeB2(b2) => b2.preflight().await,
		}
	}
}

/// Signed query parameters for a local upload or version-pinned read.
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LocalEvidenceQuery {
	version_id: Option<String>,
	expires: i64,
	signature: String,
}

/// Development & test immutable versioned filesystem evidence store.
/// Clones share a signing key. Restarting the host invalidates outstanding URLs.
#[derive(Clone)]
pub struct LocalEvidenceStorage {
	root: PathBuf,
	public_origin: String,
	signing_key: [u8; 32],
}

impl std::fmt::Debug for LocalEvidenceStorage {
	fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
		f.debug_struct("LocalEvidenceStorage")
			.field("root", &self.root)
			.field("public_origin", &self.public_origin)
			.finish_non_exhaustive()
	}
}

impl LocalEvidenceStorage {
	#[must_use]
	pub fn new(root: PathBuf, public_origin: String) -> Self {
		let mut signing_key = [0; 32];
		getrandom::getrandom(&mut signing_key)
			.expect("local evidence signing requires OS randomness");
		Self {
			root,
			public_origin,
			signing_key,
		}
	}

	fn request_mac(&self, method: &str, key: &str, binding: &str, expires: i64) -> HmacSha256 {
		let mut mac = HmacSha256::new_from_slice(&self.signing_key).expect("valid HMAC key");
		// Object keys and version IDs reject control characters. PUT binds the
		// reserved Content-Type in place of the immutable GET version.
		mac.update(format!("{method}\n{key}\n{binding}\n{expires}").as_bytes());
		mac
	}

	fn verify(
		&self,
		method: &str,
		key: &str,
		binding: &str,
		query: &LocalEvidenceQuery,
		now: DateTime<Utc>,
	) -> bool {
		if query.expires <= now.timestamp_millis() || validate_object_key(key).is_err() {
			return false;
		}
		let Ok(signature) = URL_SAFE_NO_PAD.decode(&query.signature) else {
			return false;
		};
		self.request_mac(method, key, binding, query.expires)
			.verify_slice(&signature)
			.is_ok()
	}

	/// Check the upload grant before accepting any body bytes.
	#[must_use]
	pub fn authorizes_put(
		&self,
		key: &str,
		mime: &str,
		query: &LocalEvidenceQuery,
		now: DateTime<Utc>,
	) -> bool {
		query.version_id.is_none() && self.verify("PUT", key, mime, query, now)
	}

	/// Return only the immutable version covered by a live read grant.
	#[must_use]
	pub fn authorized_version<'a>(
		&self,
		key: &str,
		query: &'a LocalEvidenceQuery,
		now: DateTime<Utc>,
	) -> Option<&'a str> {
		let version = query.version_id.as_deref()?;
		validate_version_id(version).ok()?;
		self.verify("GET", key, version, query, now)
			.then_some(version)
	}

	fn inspection(bytes: &[u8], content_type: String) -> Inspection {
		let digest = sha256_hex(bytes);
		Inspection {
			version_id: format!("v1-{}", &digest[..24]),
			byte_length: bytes.len() as u64,
			sha256_digest: digest,
			content_type,
			container_types: container_types(bytes),
		}
	}

	/// Store immutable original bytes and return the newly minted `version_id` and SHA-256.
	pub fn put_bytes(
		&self,
		object_key: &str,
		mime_type: &str,
		bytes: &[u8],
	) -> Result<(String, Inspection), StorageError> {
		validate_object_key(object_key)?;
		let inspection = Self::inspection(bytes, mime_type.to_owned());
		let path = self.version_path(object_key, &inspection.version_id)?;
		if let Some(parent) = path.parent() {
			fs::create_dir_all(parent)?;
		}
		// Never overwrite an existing immutable version.
		if !path.exists() {
			fs::write(&path, bytes)?;
			fs::write(self.meta_path(&path), mime_type.as_bytes())?;
		}
		Ok((inspection.version_id.clone(), inspection))
	}

	pub fn read_bytes(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(Vec<u8>, String), StorageError> {
		let (bytes, inspection) = self.read_original(object_key, version_id)?;
		Ok((bytes, inspection.content_type))
	}

	fn read_original(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(Vec<u8>, Inspection), StorageError> {
		let path = self.version_path(object_key, version_id)?;
		if !path.is_file() {
			return Err(StorageError::NotFound);
		}
		let bytes = fs::read(&path)?;
		let inspection = Self::inspection(&bytes, fs::read_to_string(self.meta_path(&path))?);
		if inspection.version_id != version_id {
			return Err(StorageError::InvalidKey);
		}
		Ok((bytes, inspection))
	}

	pub fn version_file_path(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<PathBuf, StorageError> {
		self.version_path(object_key, version_id)
	}

	fn presign_put(
		&self,
		object_key: &str,
		mime_type: &str,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedUpload, StorageError> {
		let expires_at = now + chrono::Duration::seconds(i64::from(ttl_seconds.min(300)));
		let expires = expires_at.timestamp_millis();
		let mac = self.request_mac("PUT", object_key, mime_type, expires);
		let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
		let mut headers = BTreeMap::new();
		headers.insert("content-type".to_owned(), mime_type.to_owned());
		Ok(PresignedUpload {
			object_key: object_key.to_owned(),
			upload_url: format!(
				"{}/_verily/local-evidence/{}?expires={expires}&signature={signature}",
				self.public_origin,
				uri_encode_path(object_key)
			),
			headers,
			expires_at,
		})
	}

	fn presign_get_version(
		&self,
		object_key: &str,
		version_id: &str,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedRead, StorageError> {
		let expires_at = now + chrono::Duration::seconds(i64::from(ttl_seconds.min(600)));
		let expires = expires_at.timestamp_millis();
		let mac = self.request_mac("GET", object_key, version_id, expires);
		let signature = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
		Ok(PresignedRead {
			url: format!(
				"{}/_verily/local-evidence/{}?versionId={}&expires={expires}&signature={signature}",
				self.public_origin,
				uri_encode_path(object_key),
				uri_encode_component(version_id)
			),
			expires_at,
		})
	}

	fn inspect_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<Inspection, StorageError> {
		let (_, inspection) = self.read_original(object_key, version_id)?;
		Ok(inspection)
	}

	fn delete_version(&self, object_key: &str, version_id: &str) -> Result<(), StorageError> {
		let path = self.version_path(object_key, version_id)?;
		let _ = fs::remove_file(&path);
		let _ = fs::remove_file(self.meta_path(&path));
		Ok(())
	}

	fn delete_object(&self, object_key: &str) -> Result<(), StorageError> {
		let prefix = Self::version_prefix(object_key);
		let entries = match fs::read_dir(&self.root) {
			Ok(entries) => entries,
			Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
			Err(error) => return Err(error.into()),
		};
		for entry in entries {
			let entry = entry?;
			if entry
				.file_name()
				.to_str()
				.is_some_and(|name| name.starts_with(&prefix))
			{
				fs::remove_file(entry.path())?;
			}
		}
		Ok(())
	}

	fn version_prefix(object_key: &str) -> String {
		format!("{}__", object_key.replace('/', "__"))
	}

	fn version_path(&self, object_key: &str, version_id: &str) -> Result<PathBuf, StorageError> {
		validate_object_key(object_key)?;
		validate_version_id(version_id)?;
		let prefix = Self::version_prefix(object_key);
		Ok(self.root.join(format!("{prefix}{version_id}.bin")))
	}

	fn meta_path(&self, path: &Path) -> PathBuf {
		path.with_extension("mime")
	}
}

/// How long Backblaze may take to accept a connection, to answer, or to send
/// the next piece of a file. A large file may take as long as it needs.
const B2_SILENCE: std::time::Duration = std::time::Duration::from_secs(30);

fn b2_client(silence: std::time::Duration) -> reqwest::Client {
	reqwest::Client::builder()
		.connect_timeout(silence)
		.read_timeout(silence)
		// Digests and sizes are those of the stored bytes, so an object
		// labelled as compressed must not be unpacked on the way.
		.no_gzip()
		.no_brotli()
		.no_deflate()
		.no_zstd()
		.build()
		.expect("an HTTP client with these options builds")
}

/// Production Backblaze B2 S3-compatible storage using AWS Signature V4.
#[derive(Debug, Clone)]
pub struct BackblazeB2Storage {
	pub bucket: String,
	pub region: String,
	pub endpoint: String,
	pub access_key_id: String,
	pub secret_access_key: String,
	http: reqwest::Client,
}

impl BackblazeB2Storage {
	fn host(&self) -> Result<String, StorageError> {
		let parsed = url::Url::parse(&self.endpoint)
			.map_err(|_| StorageError::Config("invalid B2 endpoint URL"))?;
		let host = parsed
			.host_str()
			.ok_or(StorageError::Config("missing host in B2 endpoint"))?;
		Ok(match parsed.port() {
			Some(port) => format!("{host}:{port}"),
			None => host.to_owned(),
		})
	}

	/// Generate an AWS Signature V4 presigned PUT URL for uploading one original.
	///
	/// The type and size are signed, so storage refuses any other. Every HTTP
	/// client sends the length itself; only the type is a header to set.
	pub fn presign_put(
		&self,
		object_key: &str,
		mime_type: &str,
		byte_length: u64,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedUpload, StorageError> {
		let byte_length = byte_length.to_string();
		let url = self.sign_presigned(
			"PUT",
			&self.object_uri(object_key),
			Vec::new(),
			&[
				("content-length", byte_length.as_str()),
				("content-type", mime_type),
			],
			now,
			ttl_seconds,
		)?;
		let mut headers = BTreeMap::new();
		headers.insert("content-type".to_owned(), mime_type.to_owned());
		Ok(PresignedUpload {
			object_key: object_key.to_owned(),
			upload_url: url,
			headers,
			expires_at: now + chrono::Duration::seconds(i64::from(ttl_seconds)),
		})
	}

	/// Generate an AWS Signature V4 presigned GET URL pinned to `versionId`.
	pub fn presign_get_version(
		&self,
		object_key: &str,
		version_id: &str,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<PresignedRead, StorageError> {
		let url = self.presign_s3v4("GET", object_key, Some(version_id), now, ttl_seconds)?;
		Ok(PresignedRead {
			url,
			expires_at: now + chrono::Duration::seconds(i64::from(ttl_seconds)),
		})
	}

	/// Download an immutable object version and return its raw bytes and content type
	/// (bounded to the largest accepted upload).
	pub async fn read_version_bytes(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(Vec<u8>, String), StorageError> {
		let (mut resp, content_type) = self.open_version(object_key, version_id).await?;
		let mut bytes = Vec::new();
		while let Some(chunk) = resp.chunk().await.map_err(transport)? {
			if (bytes.len() + chunk.len()) as u64 > MAX_BYTES {
				return Err(too_large());
			}
			bytes.extend_from_slice(&chunk);
		}
		Ok((bytes, content_type))
	}

	/// Starts reading one version, refusing one that says it is too large.
	async fn open_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(reqwest::Response, String), StorageError> {
		let read = self.presign_get_version(object_key, version_id, Utc::now(), 120)?;
		let resp = self.http.get(&read.url).send().await.map_err(transport)?;
		if resp.status() == reqwest::StatusCode::NOT_FOUND {
			return Err(StorageError::NotFound);
		}
		if !resp.status().is_success() {
			return Err(StorageError::Transport(format!("HTTP {}", resp.status())));
		}
		if resp
			.content_length()
			.is_some_and(|length| length > MAX_BYTES)
		{
			return Err(too_large());
		}
		let content_type = resp
			.headers()
			.get(reqwest::header::CONTENT_TYPE)
			.and_then(|v| v.to_str().ok())
			.unwrap_or("application/octet-stream")
			.to_owned();
		Ok((resp, content_type))
	}

	/// Read an immutable object version end to end for its exact SHA-256, length
	/// and container. It is hashed as it arrives and never held in memory.
	pub async fn inspect_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<Inspection, StorageError> {
		let (mut resp, content_type) = self.open_version(object_key, version_id).await?;
		let mut hash = Sha256::new();
		let mut signature = Vec::with_capacity(SIGNATURE_BYTES);
		let mut byte_length = 0_u64;
		while let Some(chunk) = resp.chunk().await.map_err(transport)? {
			byte_length += chunk.len() as u64;
			if byte_length > MAX_BYTES {
				return Err(too_large());
			}
			hash.update(&chunk);
			let wanted = (SIGNATURE_BYTES - signature.len()).min(chunk.len());
			signature.extend_from_slice(&chunk[..wanted]);
		}
		Ok(Inspection {
			version_id: version_id.to_owned(),
			byte_length,
			sha256_digest: hex_encode(&hash.finalize()),
			content_type,
			container_types: container_types(&signature),
		})
	}

	/// Permanently delete every version and delete marker at one key.
	pub async fn delete_object(&self, object_key: &str) -> Result<(), StorageError> {
		for _ in 0..MAX_DELETE_ROUNDS {
			let versions = self.list_versions(object_key).await?;
			if versions.is_empty() {
				return Ok(());
			}
			for version in versions {
				self.delete_version(object_key, &version).await?;
			}
		}
		Err(StorageError::Transport(
			"evidence object still has versions".to_owned(),
		))
	}

	/// Up to 1,000 version ids stored at exactly `object_key`.
	async fn list_versions(&self, object_key: &str) -> Result<Vec<String>, StorageError> {
		let url = self.presign_bucket_query(
			"GET",
			vec![
				("versions".to_owned(), String::new()),
				("prefix".to_owned(), object_key.to_owned()),
			],
			Utc::now(),
			120,
		)?;
		let resp = self.http.get(&url).send().await.map_err(transport)?;
		if !resp.status().is_success() {
			return Err(StorageError::Transport(format!("HTTP {}", resp.status())));
		}
		let versions = listed_versions(&resp.text().await.map_err(transport)?, object_key)
			.ok_or_else(|| {
				StorageError::Transport("the list of stored versions could not be read".to_owned())
			})?;
		for version in &versions {
			validate_version_id(version)?;
		}
		Ok(versions)
	}

	/// Permanently delete a specific immutable version (cleanup / retention expiry).
	pub async fn delete_version(
		&self,
		object_key: &str,
		version_id: &str,
	) -> Result<(), StorageError> {
		let url = self.presign_s3v4("DELETE", object_key, Some(version_id), Utc::now(), 120)?;
		let resp = self.http.delete(&url).send().await.map_err(transport)?;
		if !resp.status().is_success() && resp.status() != reqwest::StatusCode::NOT_FOUND {
			return Err(StorageError::Transport(format!("HTTP {}", resp.status())));
		}
		Ok(())
	}

	/// Preflight check: verify the bucket exists, is reachable with configured credentials,
	/// and has versioning enabled (`?versioning`).
	pub async fn preflight(&self) -> Result<(), StorageError> {
		let url = self.presign_bucket_query(
			"GET",
			vec![("versioning".to_owned(), String::new())],
			Utc::now(),
			60,
		)?;
		let resp = self.http.get(&url).send().await.map_err(transport)?;
		if !resp.status().is_success() {
			return Err(StorageError::Transport(format!(
				"bucket preflight failed with HTTP {}",
				resp.status()
			)));
		}
		let body = resp.text().await.map_err(transport)?;
		if !body.contains("<Status>Enabled</Status>") {
			return Err(StorageError::Config(
				"Backblaze B2 evidence bucket must have object versioning enabled",
			));
		}
		Ok(())
	}

	fn presign_s3v4(
		&self,
		method: &str,
		object_key: &str,
		version_id: Option<&str>,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<String, StorageError> {
		let mut extra = Vec::new();
		if let Some(vid) = version_id {
			extra.push(("versionId".to_owned(), vid.to_owned()));
		}
		self.sign_presigned(
			method,
			&self.object_uri(object_key),
			extra,
			&[],
			now,
			ttl_seconds,
		)
	}

	fn object_uri(&self, object_key: &str) -> String {
		format!(
			"/{}/{}",
			uri_encode_path(&self.bucket),
			uri_encode_path(object_key)
		)
	}

	fn presign_bucket_query(
		&self,
		method: &str,
		query: Vec<(String, String)>,
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<String, StorageError> {
		let bucket_uri = format!("/{}", uri_encode_path(&self.bucket));
		self.sign_presigned(method, &bucket_uri, query, &[], now, ttl_seconds)
	}

	/// `signed_headers` are lower-case, sorted, and sort before `host`. The
	/// caller must send each with exactly this value.
	fn sign_presigned(
		&self,
		method: &str,
		canonical_uri: &str,
		mut extra_query: Vec<(String, String)>,
		signed_headers: &[(&str, &str)],
		now: DateTime<Utc>,
		ttl_seconds: u32,
	) -> Result<String, StorageError> {
		let host = self.host()?;
		let headers = signed_headers
			.iter()
			.copied()
			.chain([("host", host.as_str())]);
		let header_names = headers
			.clone()
			.map(|(name, _)| name)
			.collect::<Vec<_>>()
			.join(";");
		let canonical_headers = headers
			.map(|(name, value)| format!("{name}:{value}\n"))
			.collect::<String>();
		let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
		let date_stamp = now.format("%Y%m%d").to_string();
		let credential_scope = format!("{date_stamp}/{}/s3/aws4_request", self.region);
		let credential = format!("{}/{credential_scope}", self.access_key_id);
		let expires = ttl_seconds.clamp(1, 604_800).to_string();

		extra_query.push(("X-Amz-Algorithm".to_owned(), "AWS4-HMAC-SHA256".to_owned()));
		extra_query.push(("X-Amz-Credential".to_owned(), credential));
		extra_query.push(("X-Amz-Date".to_owned(), amz_date.clone()));
		extra_query.push(("X-Amz-Expires".to_owned(), expires));
		extra_query.push(("X-Amz-SignedHeaders".to_owned(), header_names.clone()));
		extra_query.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.cmp(&b.1)));

		let canonical_query = extra_query
			.iter()
			.map(|(k, v)| format!("{}={}", uri_encode_component(k), uri_encode_component(v)))
			.collect::<Vec<_>>()
			.join("&");
		let canonical_request = format!(
			"{method}\n{canonical_uri}\n{canonical_query}\n{canonical_headers}\n{header_names}\nUNSIGNED-PAYLOAD"
		);
		let string_to_sign = format!(
			"AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
			sha256_hex(canonical_request.as_bytes())
		);
		let k_date = hmac_sha256(
			format!("AWS4{}", self.secret_access_key).as_bytes(),
			date_stamp.as_bytes(),
		);
		let k_region = hmac_sha256(&k_date, self.region.as_bytes());
		let k_service = hmac_sha256(&k_region, b"s3");
		let k_signing = hmac_sha256(&k_service, b"aws4_request");
		let signature = hex_encode(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

		Ok(format!(
			"{}{}?{}&X-Amz-Signature={}",
			self.endpoint, canonical_uri, canonical_query, signature
		))
	}
}

fn transport(error: reqwest::Error) -> StorageError {
	// The URL carries a signature, so it stays out of logs.
	StorageError::Transport(error.without_url().to_string())
}

fn too_large() -> StorageError {
	StorageError::Transport("evidence object is larger than any accepted upload".to_owned())
}

/// The version ids a `ListObjectVersions` reply gives for exactly
/// `object_key`, delete markers included. Keys are server-made and hold
/// nothing XML escapes, so an escaped key is never ours.
///
/// `None` when the reply is anything but a complete list. Reading that as an
/// empty one would forget a recording that is still stored.
fn listed_versions(xml: &str, object_key: &str) -> Option<Vec<String>> {
	let (_, list) = xml.split_once("<ListVersionsResult")?;
	let (list, _) = list.split_once("</ListVersionsResult>")?;
	let mut versions = Vec::new();
	for tag in ["Version", "DeleteMarker"] {
		let close = format!("</{tag}>");
		for entry in list.split(&format!("<{tag}>")).skip(1) {
			let (entry, _) = entry.split_once(&close)?;
			if xml_text(entry, "Key")? == object_key {
				versions.push(xml_text(entry, "VersionId")?.to_owned());
			}
		}
	}
	Some(versions)
}

fn xml_text<'a>(entry: &'a str, tag: &str) -> Option<&'a str> {
	let (_, rest) = entry.split_once(&format!("<{tag}>"))?;
	Some(rest.split_once(&format!("</{tag}>"))?.0)
}

fn validate_object_key(key: &str) -> Result<(), StorageError> {
	if key.is_empty()
		|| key.len() > 256
		|| key.starts_with('/')
		|| key.contains("..")
		|| key.contains('\\')
		|| key
			.bytes()
			.any(|b| b.is_ascii_control() || b == b'?' || b == b'#')
	{
		return Err(StorageError::InvalidKey);
	}
	Ok(())
}

fn validate_version_id(version_id: &str) -> Result<(), StorageError> {
	if version_id.is_empty()
		|| version_id.len() > 128
		|| version_id
			.chars()
			.any(|c| c.is_ascii_control() || matches!(c, '/' | '\\' | '?' | '#' | '&' | '='))
	{
		return Err(StorageError::InvalidKey);
	}
	Ok(())
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
	let mut mac = HmacSha256::new_from_slice(key).expect("HMAC accepts any key length");
	mac.update(data);
	mac.finalize().into_bytes().into()
}

fn sha256_hex(bytes: &[u8]) -> String {
	hex_encode(&Sha256::digest(bytes))
}

fn hex_encode(bytes: &[u8]) -> String {
	let mut out = String::with_capacity(bytes.len() * 2);
	for b in bytes {
		use std::fmt::Write as _;
		let _ = write!(out, "{b:02x}");
	}
	out
}

pub(crate) fn uri_encode_component(input: &str) -> String {
	let mut out = String::with_capacity(input.len());
	for byte in input.bytes() {
		if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
			out.push(byte as char);
		} else {
			use std::fmt::Write as _;
			let _ = write!(out, "%{byte:02X}");
		}
	}
	out
}

fn uri_encode_path(input: &str) -> String {
	input
		.split('/')
		.map(uri_encode_component)
		.collect::<Vec<_>>()
		.join("/")
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn local_grants_expire_and_only_clones_share_the_key() {
		let new_store = || LocalEvidenceStorage::new("unused".into(), "http://localhost".into());
		let store = new_store();
		assert!(!format!("{store:?}").contains(&format!("{:?}", store.signing_key)));
		let now = Utc::now();
		let key = "evidence/clip.mp4";
		let put = store.presign_put(key, "video/mp4", now, 900).unwrap();
		assert_eq!(put.expires_at, now + chrono::Duration::minutes(5));
		let (_, signature) = put.upload_url.split_once("&signature=").unwrap();
		let grant = LocalEvidenceQuery {
			version_id: None,
			expires: put.expires_at.timestamp_millis(),
			signature: signature.to_owned(),
		};
		assert!(store.clone().authorizes_put(key, "video/mp4", &grant, now));
		assert!(!new_store().authorizes_put(key, "video/mp4", &grant, now));
		assert!(!store.authorizes_put(key, "video/mp4", &grant, put.expires_at));
		let read = store.presign_get_version(key, "version", now, 900).unwrap();
		assert_eq!(read.expires_at, now + chrono::Duration::minutes(10));
	}

	fn b2() -> BackblazeB2Storage {
		BackblazeB2Storage {
			bucket: "verily-evidence".into(),
			region: "us-west-004".into(),
			endpoint: "https://s3.us-west-004.backblazeb2.com".into(),
			access_key_id: "key-id".into(),
			secret_access_key: "secret".into(),
			http: reqwest::Client::new(),
		}
	}

	#[test]
	fn an_upload_url_is_signed_for_one_type_and_size() {
		let now = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
		let sign = |mime: &str, length: u64| {
			b2().presign_put("action-evidence/clip.mp4", mime, length, now, 300)
				.unwrap()
				.upload_url
		};
		let url = sign("video/mp4", 1024);
		assert!(url.contains("X-Amz-SignedHeaders=content-length%3Bcontent-type%3Bhost"));
		assert!(url.contains("X-Amz-Expires=300"));
		// The signature Amazon's boto3 makes for this same request.
		assert!(url.ends_with(
			"X-Amz-Signature=75c149ef6f150bb07bbba9d682b70233ad19d61eaa9fe05f18e9a842c1599566"
		));
		assert_ne!(url, sign("video/mp4", 1025));
		assert_ne!(url, sign("video/webm", 1024));
		let read = b2()
			.presign_get_version("action-evidence/clip.mp4", "4_z1", now, 300)
			.unwrap();
		assert!(read.url.contains("X-Amz-SignedHeaders=host&"));
	}

	/// Otherwise the maintenance would wait for it for good.
	#[tokio::test]
	async fn storage_that_never_answers_is_given_up_on() {
		// It takes connections, and nobody ever reads from them.
		let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let storage = BackblazeB2Storage {
			endpoint: format!("http://{}", silent.local_addr().unwrap()),
			http: b2_client(std::time::Duration::from_millis(50)),
			..b2()
		};
		let tried = tokio::time::timeout(
			std::time::Duration::from_secs(20),
			storage.delete_version("action-evidence/clip.mp4", "4_z1"),
		);
		assert!(matches!(
			tried.await.expect("it gives up by itself"),
			Err(StorageError::Transport(_))
		));
	}

	#[test]
	fn a_version_list_yields_only_the_exact_key() {
		let xml = "<?xml version=\"1.0\"?><ListVersionsResult><Prefix>a/clip.mp4</Prefix>\
			<Version><Key>a/clip.mp4</Key><VersionId>4_z1</VersionId></Version>\
			<Version><Key>a/clip.mp4.bak</Key><VersionId>4_z2</VersionId></Version>\
			<DeleteMarker><Key>a/clip.mp4</Key><VersionId>4_z3</VersionId></DeleteMarker>\
			</ListVersionsResult>";
		let read = |xml: &str| listed_versions(xml, "a/clip.mp4");
		assert_eq!(read(xml).unwrap(), ["4_z1", "4_z3"]);
		let empty = "<ListVersionsResult><Name>verily</Name></ListVersionsResult>";
		assert_eq!(read(empty).unwrap(), [""; 0]);
		for unreadable in [
			"",
			"<html>",
			xml.strip_suffix("</ListVersionsResult>").unwrap(),
			&xml.replace("<VersionId>4_z3</VersionId>", ""),
			&xml.replace("</DeleteMarker>", ""),
		] {
			assert_eq!(read(unreadable), None, "{unreadable}");
		}
	}

	#[tokio::test]
	async fn deleting_an_object_removes_every_version_of_that_object_only() {
		let dir = std::env::temp_dir().join(format!("verily_store_delete_{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		let local = LocalEvidenceStorage::new(dir.clone(), "http://127.0.0.1:8184".to_owned());
		let store = EvidenceStore::Local(local.clone());
		// Nothing was ever stored, so there is nothing to delete.
		store.delete_object("a/clip.mp4").await.unwrap();
		let (first, _) = local.put_bytes("a/clip.mp4", "video/mp4", b"one").unwrap();
		let (second, _) = local.put_bytes("a/clip.mp4", "video/mp4", b"two").unwrap();
		let (other, _) = local.put_bytes("a/clip.mp4a", "video/mp4", b"one").unwrap();
		store.delete_object("a/clip.mp4").await.unwrap();
		for version in [first, second] {
			assert!(matches!(
				local.read_bytes("a/clip.mp4", &version),
				Err(StorageError::NotFound)
			));
		}
		assert!(local.read_bytes("a/clip.mp4a", &other).is_ok());
		let _ = fs::remove_dir_all(&dir);
	}

	#[tokio::test]
	async fn local_storage_pins_immutable_versions_and_deletes_cleanly() {
		let dir = std::env::temp_dir().join(format!("verily_store_test_{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		let local = LocalEvidenceStorage::new(dir.clone(), "http://127.0.0.1:8184".to_owned());
		let (vid, info) = local
			.put_bytes("evidence/att-1/req-1.jpg", "image/jpeg", b"hello-proof")
			.unwrap();
		assert_eq!(info.byte_length, 11);
		assert_eq!(info.version_id, vid);

		let store = EvidenceStore::Local(local);
		let (raw_bytes, raw_mime) = store
			.read_version_bytes("evidence/att-1/req-1.jpg", &vid)
			.await
			.unwrap();
		assert_eq!(raw_bytes, b"hello-proof");
		assert_eq!(raw_mime, "image/jpeg");
		let inspected = store
			.inspect_version("evidence/att-1/req-1.jpg", &vid)
			.await
			.unwrap();
		assert_eq!(inspected.sha256_digest, info.sha256_digest);
		let read = store
			.presign_get_version("evidence/att-1/req-1.jpg", &vid, Utc::now(), 120)
			.unwrap();
		assert!(read.url.contains(&format!("versionId={vid}")));

		let EvidenceStore::Local(local) = &store else {
			unreachable!();
		};
		let file = local
			.version_file_path("evidence/att-1/req-1.jpg", &vid)
			.unwrap();
		fs::write(file, b"replaced").unwrap();
		assert!(matches!(
			local.read_bytes("evidence/att-1/req-1.jpg", &vid),
			Err(StorageError::InvalidKey)
		));

		store
			.delete_version("evidence/att-1/req-1.jpg", &vid)
			.await
			.unwrap();
		assert!(matches!(
			store
				.read_version_bytes("evidence/att-1/req-1.jpg", &vid)
				.await,
			Err(StorageError::NotFound)
		));
		assert!(matches!(
			store
				.inspect_version("evidence/att-1/req-1.jpg", &vid)
				.await,
			Err(StorageError::NotFound)
		));
		let _ = fs::remove_dir_all(&dir);
	}

	#[tokio::test]
	async fn evidence_labelled_as_compressed_is_read_as_it_is_stored() {
		use std::io::Read as _;
		use std::io::Write as _;

		let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
		packed
			.write_all(b"what the uploader wants us to see")
			.unwrap();
		let stored = packed.finish().unwrap();

		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		let endpoint = format!("http://{}", listener.local_addr().unwrap());
		let answer = stored.clone();
		let bucket = std::thread::spawn(move || {
			let (mut stream, _) = listener.accept().unwrap();
			let mut asked = Vec::new();
			while !asked.ends_with(b"\r\n\r\n") {
				let mut byte = [0];
				stream.read_exact(&mut byte).unwrap();
				asked.push(byte[0]);
			}
			let head = format!(
				"HTTP/1.1 200 OK\r\nContent-Type: video/mp4\r\nContent-Encoding: \
				 gzip\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
				answer.len()
			);
			stream.write_all(head.as_bytes()).unwrap();
			stream.write_all(&answer).unwrap();
			String::from_utf8(asked).unwrap()
		});
		let store = EvidenceStore::from_config(StorageConfig::BackblazeB2 {
			bucket: "evidence".to_owned(),
			region: "test".to_owned(),
			endpoint,
			access_key_id: "id".to_owned(),
			secret_access_key: "key".to_owned(),
		});
		let seen = store.inspect_version("att/ev.mp4", "ver_1").await.unwrap();
		assert_eq!(seen.byte_length, stored.len() as u64);
		assert_eq!(seen.sha256_digest, sha256_hex(&stored));
		let asked = bucket.join().unwrap().to_lowercase();
		assert!(!asked.contains("accept-encoding"), "{asked}");
	}

	#[test]
	fn b2_presign_generates_sigv4_version_pinned_https_url() {
		let cfg = StorageConfig::from_env(
			[
				("VERILY_EVIDENCE_STORAGE_MODE", "b2"),
				("VERILY_B2_BUCKET", "verily-private-evidence"),
				("VERILY_B2_REGION", "us-west-004"),
				(
					"VERILY_B2_ENDPOINT",
					"https://s3.us-west-004.backblazeb2.com",
				),
				("VERILY_B2_KEY_ID", "keyid123"),
				("VERILY_B2_APPLICATION_KEY", "secret456"),
			],
			"/tmp",
		)
		.unwrap();
		let store = EvidenceStore::from_config(cfg);
		let read = store
			.presign_get_version("att/ev.mp4", "ver_abc123", Utc::now(), 300)
			.unwrap();
		assert!(read.url.starts_with(
			"https://s3.us-west-004.backblazeb2.com/verily-private-evidence/att/ev.mp4?"
		));
		assert!(read.url.contains("versionId=ver_abc123"));
		assert!(read.url.contains("X-Amz-Algorithm=AWS4-HMAC-SHA256"));
		assert!(read.url.contains("X-Amz-Signature="));
		// Must be accepted by OpenRouter's IssuedMediaUrl validator!
		assert!(crate::openrouter::IssuedMediaUrl::issue(&read.url, "ver_abc123").is_some());
	}
}
