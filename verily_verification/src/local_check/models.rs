//! The pinned model files, checked on every load.

use std::path::PathBuf;
use std::time::Duration;

use mediapipe::models::ModelCache;
use mediapipe::models::ModelPin;
use tokio::sync::Mutex;

use super::Unavailable;

const DOWNLOAD_LIMIT: Duration = Duration::from_secs(60);

/// Keeps each pinned model in one directory. The release image ships them
/// there; anywhere else the first replay downloads the one it needs.
#[derive(Debug)]
pub(super) struct ModelStore {
	cache: ModelCache,
	/// One download at a time, since each writes the same file.
	download: Mutex<()>,
}

impl ModelStore {
	pub(super) fn new(directory: impl Into<PathBuf>) -> Self {
		Self {
			cache: ModelCache::new(directory),
			download: Mutex::new(()),
		}
	}

	/// The model's path, after checking its length and SHA-256 again. A file
	/// that no longer matches is thrown away and downloaded again.
	pub(super) async fn load(&self, pin: &ModelPin) -> Result<PathBuf, Unavailable> {
		if let Some(path) = self.cached(pin).await {
			return Ok(path);
		}
		let _one = self.download.lock().await;
		if let Some(path) = self.cached(pin).await {
			return Ok(path);
		}
		let bytes = download(pin).await?;
		if pin.verify_bytes(&bytes).is_err() {
			return Err(Unavailable::ModelDigest);
		}
		let (cache, pin) = (self.cache.clone(), pin.clone());
		tokio::task::spawn_blocking(move || cache.store_verified(&pin, &bytes))
			.await
			.ok()
			.and_then(Result::ok)
			.ok_or(Unavailable::ModelDownload)
	}

	async fn cached(&self, pin: &ModelPin) -> Option<PathBuf> {
		let (cache, pin) = (self.cache.clone(), pin.clone());
		tokio::task::spawn_blocking(move || cache.load_verified(&pin))
			.await
			.ok()?
			.ok()
			.map(|(path, _)| path)
	}
}

/// Reads no further than the pinned length and follows no redirect.
async fn download(pin: &ModelPin) -> Result<Vec<u8>, Unavailable> {
	let failed = |_| Unavailable::ModelDownload;
	let mut response = reqwest::Client::builder()
		.redirect(reqwest::redirect::Policy::none())
		.timeout(DOWNLOAD_LIMIT)
		.build()
		.map_err(failed)?
		.get(&pin.url)
		.send()
		.await
		.map_err(failed)?;
	if response.status() != reqwest::StatusCode::OK {
		return Err(Unavailable::ModelDownload);
	}
	let mut bytes = Vec::new();
	while let Some(chunk) = response.chunk().await.map_err(failed)? {
		bytes.extend_from_slice(&chunk);
		if bytes.len() > pin.byte_length {
			return Err(Unavailable::ModelDigest);
		}
	}
	Ok(bytes)
}

#[cfg(test)]
mod tests {
	use super::*;

	/// Serves `body` once and returns its address.
	async fn serve(status: &'static str, body: &'static [u8]) -> String {
		use tokio::io::AsyncReadExt as _;
		use tokio::io::AsyncWriteExt as _;

		let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
		let address = listener.local_addr().unwrap();
		tokio::spawn(async move {
			let (mut socket, _) = listener.accept().await.unwrap();
			let _ = socket.read(&mut [0; 1024]).await;
			let head = format!(
				"HTTP/1.1 {status}\r\ncontent-length: {}\r\nlocation: /other\r\nconnection: close\r\n\r\n",
				body.len()
			);
			let _ = socket.write_all(head.as_bytes()).await;
			let _ = socket.write_all(body).await;
		});
		format!("http://{address}/model")
	}

	fn pin(url: String, contents: &[u8]) -> ModelPin {
		ModelPin {
			url,
			byte_length: contents.len(),
			sha256: mediapipe::models::sha256_hex(contents),
			..super::super::model_pin_for(verily_shared::LocalCheckTask::Gesture)
		}
	}

	#[tokio::test]
	async fn a_download_is_bounded_and_never_redirected() {
		let url = serve("200 OK", b"model").await;
		assert_eq!(download(&pin(url, b"model")).await, Ok(b"model".to_vec()));

		let url = serve("200 OK", b"model and more").await;
		assert_eq!(
			download(&pin(url, b"model")).await,
			Err(Unavailable::ModelDigest)
		);

		for status in ["302 Found", "404 Not Found"] {
			let url = serve(status, b"model").await;
			assert_eq!(
				download(&pin(url, b"model")).await,
				Err(Unavailable::ModelDownload),
				"{status}"
			);
		}
	}
}
