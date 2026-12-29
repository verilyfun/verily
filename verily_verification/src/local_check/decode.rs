//! Turns a proof into model input with `ffmpeg` and `ffprobe`.
//!
//! The file came from a participant, so each run gets an argument list and no
//! shell, no secrets in its environment, local files only, and a limit on its
//! time, its output and the size of the pictures it decodes.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use mediapipe::MpImage;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::time::Instant;
use tokio::time::timeout_at;

use super::MAX_FRAMES;
use super::Unavailable;

/// What the sound model listens at.
pub(super) const SAMPLE_RATE: u32 = 16_000;
/// Past the five minutes a rule may ask for, so that a recording that is too
/// long is measured as too long.
const MAX_AUDIO_SECONDS: usize = 302;
/// The first video track that is not a cover picture. The track that is
/// measured has to be the track that is judged, and left alone `ffmpeg` picks
/// the one with the most pixels.
const VIDEO_TRACK: &str = "V:0";
/// The longest side of a frame the picture models see.
const MAX_SIDE: usize = 640;
/// The largest picture that is decoded at all, above any phone's camera.
const MAX_PIXELS: &str = "210000000";
/// Room for the packet times of a five-minute video.
const MAX_TIMES_BYTES: usize = 2 * 1024 * 1024;
/// One run of a decoder.
const RUN_LIMIT: Duration = Duration::from_secs(20);
/// Every run for one proof, well inside the ten minutes a check may take.
const TOTAL_LIMIT: Duration = Duration::from_secs(90);

/// The photo, upright and at most 640 pixels on the longer side.
pub(super) async fn photo(media: &Path) -> Result<MpImage, Unavailable> {
	// A phone can store one photo as many tiles, so `ffmpeg` chooses here.
	frame_at(media, None, Instant::now() + TOTAL_LIMIT)
		.await?
		.ok_or(Unavailable::MediaDecode)
}

/// A sampled video.
#[derive(Debug, PartialEq)]
pub(super) struct Video {
	/// Different frames spread evenly over the whole video, upright and at most
	/// 640 pixels on the longer side.
	pub(super) frames: Vec<MpImage>,
	/// How many of the [`MAX_FRAMES`] parts have no frame that can be read.
	pub(super) missing: usize,
	pub(super) length: Duration,
}

pub(super) async fn video(media: &Path) -> Result<Video, Unavailable> {
	let deadline = Instant::now() + TOTAL_LIMIT;
	let times = frame_times(media, deadline).await?;
	let (Some(first), Some(last)) = (times.first(), times.last()) else {
		return Err(Unavailable::MediaDecode);
	};
	let length = Duration::try_from_secs_f64(last - first).map_err(|_| Unavailable::MediaDecode)?;
	let mut frames = Vec::new();
	let mut missing = 0;
	for time in sample(&times) {
		let frame = match time {
			Some(time) => frame_at(media, Some(time), deadline).await?,
			None => None,
		};
		match frame {
			Some(frame) => frames.push(frame),
			None => missing += 1,
		}
	}
	if frames.is_empty() {
		return Err(Unavailable::MediaDecode);
	}
	Ok(Video {
		frames,
		missing,
		length,
	})
}

/// Mono sound at [`SAMPLE_RATE`], and its length. Sound after
/// [`MAX_AUDIO_SECONDS`] is not read.
pub(super) async fn audio(media: &Path) -> Result<(Vec<f32>, Duration), Unavailable> {
	let seconds = MAX_AUDIO_SECONDS.to_string();
	let rate = SAMPLE_RATE.to_string();
	let mut arguments = input(media);
	arguments.extend(["-t", &seconds, "-vn", "-ac", "1", "-ar", &rate].map(OsStr::new));
	arguments.extend(["-f", "f32le", "pipe:1"].map(OsStr::new));
	let limit = MAX_AUDIO_SECONDS * SAMPLE_RATE as usize * size_of::<f32>();
	let pcm = run("ffmpeg", &arguments, limit, Instant::now() + TOTAL_LIMIT).await?;
	let (samples, _) = pcm.as_chunks::<4>();
	if samples.is_empty() {
		return Err(Unavailable::MediaDecode);
	}
	let length = Duration::from_secs(samples.len() as u64) / SAMPLE_RATE;
	let samples = samples.iter().map(|bytes| f32::from_le_bytes(*bytes));
	Ok((samples.collect(), length))
}

fn input(media: &Path) -> Vec<&OsStr> {
	let mut arguments = [
		"-nostdin",
		"-v",
		"error",
		"-protocol_whitelist",
		"file,pipe",
	]
	.map(OsStr::new)
	.to_vec();
	arguments.extend([OsStr::new("-max_pixels"), OsStr::new(MAX_PIXELS)]);
	arguments.extend([OsStr::new("-i"), media.as_os_str()]);
	arguments
}

/// One frame from each of [`MAX_FRAMES`] equal parts of the video, the one
/// nearest the part's middle, so that the beginning and the end both count.
/// `None` for a part without a frame. Its neighbour's would count twice.
///
/// `times` are the frames' times in order.
fn sample(times: &[f64]) -> Vec<Option<f64>> {
	let parts = MAX_FRAMES as f64;
	let (Some(first), Some(last)) = (times.first(), times.last()) else {
		return Vec::new();
	};
	// Each frame is shown until the next one, so the last has a length too.
	let shown = (last - first) / (times.len().max(2) - 1) as f64;
	let whole = last - first + shown;
	let mut nearest = vec![None::<(f64, f64)>; MAX_FRAMES as usize];
	for time in times {
		let place = if whole > 0.0 {
			(time - first + shown / 2.0) / whole * parts
		} else {
			0.0
		};
		let part = place.floor().clamp(0.0, parts - 1.0);
		let off = (place - part - 0.5).abs();
		let kept = &mut nearest[part as usize];
		if kept.is_none_or(|(closest, _)| off < closest) {
			*kept = Some((off, *time));
		}
	}
	nearest
		.into_iter()
		.map(|kept| kept.map(|(_, time)| time))
		.collect()
}

/// When each frame is shown, in order. A recording from a browser has no
/// length in its header, so this reads the packets instead.
async fn frame_times(media: &Path, deadline: Instant) -> Result<Vec<f64>, Unavailable> {
	let mut arguments = ["-v", "error", "-protocol_whitelist", "file"]
		.map(OsStr::new)
		.to_vec();
	arguments.extend(["-select_streams", VIDEO_TRACK].map(OsStr::new));
	arguments.extend(["-show_entries", "packet=pts_time,flags"].map(OsStr::new));
	arguments.extend(["-of", "csv=print_section=0"].map(OsStr::new));
	arguments.push(media.as_os_str());
	let listed = run("ffprobe", &arguments, MAX_TIMES_BYTES, deadline).await?;
	let listed = String::from_utf8(listed).map_err(|_| Unavailable::MediaDecode)?;
	let mut times = listed.lines().filter_map(shown_at).collect::<Vec<_>>();
	times.sort_by(f64::total_cmp);
	times.dedup();
	Ok(times)
}

/// The time in a line such as `0.066667,K__`. `None` for a packet that an edit
/// list cuts off, which carries a `D`, because it is decoded but never shown.
fn shown_at(packet: &str) -> Option<f64> {
	let mut fields = packet.split(',');
	let time = fields.next()?.trim().parse::<f64>().ok()?;
	let is_cut = fields.next().is_some_and(|flags| flags.contains('D'));
	(time.is_finite() && !is_cut).then_some(time)
}

/// The frame shown at `time` in a video, as [`frame_times`] gives it, or the
/// photo. `ffmpeg` turns the picture
/// upright and says how large it came out, which the size stored in the file
/// does not when a phone was held sideways.
async fn frame_at(
	media: &Path,
	time: Option<f64>,
	deadline: Instant,
) -> Result<Option<MpImage>, Unavailable> {
	// The first frame from here on. The time was rounded, so look a little early.
	let time = time.map(|time| format!("{:.6}", time - 0.000_5));
	let track = format!("0:{VIDEO_TRACK}");
	let scale = format!(
		"scale=w='min({MAX_SIDE},iw)':h='min({MAX_SIDE},ih)':\
		 force_original_aspect_ratio=decrease:force_divisible_by=2"
	);
	let mut arguments = Vec::new();
	if let Some(time) = &time {
		arguments.extend(["-seek_timestamp", "1", "-ss", time].map(OsStr::new));
	}
	arguments.extend(input(media));
	if time.is_some() {
		arguments.extend(["-map", &track].map(OsStr::new));
	}
	arguments.extend(["-frames:v", "1", "-an", "-vf", &scale].map(OsStr::new));
	arguments.extend(["-c:v", "ppm", "-pix_fmt", "rgb24"].map(OsStr::new));
	arguments.extend(["-f", "image2pipe", "pipe:1"].map(OsStr::new));
	let picture = run("ffmpeg", &arguments, MAX_SIDE * MAX_SIDE * 3 + 64, deadline).await?;
	if picture.is_empty() {
		return Ok(None);
	}
	parse_ppm(&picture)
		.map(Some)
		.ok_or(Unavailable::MediaDecode)
}

/// `P6`, the size, `255`, then the pixels.
fn parse_ppm(picture: &[u8]) -> Option<MpImage> {
	let mut parts = picture.splitn(4, |byte| *byte == b'\n');
	if parts.next()? != b"P6" {
		return None;
	}
	let (width, height) = std::str::from_utf8(parts.next()?).ok()?.split_once(' ')?;
	if parts.next()? != b"255" {
		return None;
	}
	let pixels = parts.next()?.to_vec();
	MpImage::from_srgb(width.parse().ok()?, height.parse().ok()?, pixels).ok()
}

/// Runs a decoder and returns what it wrote. The process is killed when it
/// takes too long or writes more than `limit` bytes. Its messages are thrown
/// away, because they can repeat text from the file.
async fn run(
	program: &str,
	arguments: &[&OsStr],
	limit: usize,
	deadline: Instant,
) -> Result<Vec<u8>, Unavailable> {
	let mut command = Command::new(program);
	command
		.args(arguments)
		.env_clear()
		.stdin(Stdio::null())
		.stdout(Stdio::piped())
		.stderr(Stdio::null())
		.kill_on_drop(true);
	if let Some(path) = std::env::var_os("PATH") {
		command.env("PATH", path);
	}
	let mut child = command.spawn().map_err(|_| Unavailable::Decoder)?;
	let stdout = child.stdout.take().ok_or(Unavailable::Decoder)?;
	let deadline = deadline.min(Instant::now() + RUN_LIMIT);
	timeout_at(deadline, async {
		let mut written = Vec::new();
		let cap = u64::try_from(limit).unwrap_or(u64::MAX).saturating_add(1);
		stdout.take(cap).read_to_end(&mut written).await.ok()?;
		if written.len() > limit {
			return None;
		}
		child.wait().await.ok()?.success().then_some(written)
	})
	.await
	.ok()
	.flatten()
	.ok_or(Unavailable::MediaDecode)
}

#[cfg(test)]
mod tests {
	use std::path::PathBuf;

	use super::*;

	/// A folder of its own for each test, removed afterwards.
	struct Folder(PathBuf);

	impl Folder {
		fn new(name: &str) -> Self {
			let path = std::env::temp_dir().join(format!(
				"verily-decode-{name}-{}-{:?}",
				std::process::id(),
				std::thread::current().id()
			));
			std::fs::create_dir_all(&path).unwrap();
			Self(path)
		}

		/// Renders a file with `ffmpeg`, which every supported host has.
		fn render(&self, name: &str, arguments: &[&str]) -> PathBuf {
			let path = self.0.join(name);
			let done = std::process::Command::new("ffmpeg")
				.args(["-nostdin", "-v", "error", "-y"])
				.args(arguments)
				.arg(&path)
				.status()
				.expect("ffmpeg must be installed to run these tests");
			assert!(done.success());
			path
		}
	}

	impl Drop for Folder {
		fn drop(&mut self) {
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	/// A few frames of a video, which can go missing at its end.
	const FRAMES: Duration = Duration::from_millis(200);
	const PATTERN: &str = "testsrc=size=1280x720:rate=15:duration=3";

	fn size(frame: &MpImage) -> (u32, u32) {
		(frame.width(), frame.height())
	}

	#[tokio::test]
	async fn a_video_is_sampled_from_its_start_to_its_end() {
		let folder = Folder::new("samples");
		// Black for its first two thirds, white for the last one.
		let video = folder.render(
			"late.mp4",
			&[
				"-f",
				"lavfi",
				"-i",
				"color=black:size=320x240:rate=15:duration=20",
				"-f",
				"lavfi",
				"-i",
				"color=white:size=320x240:rate=15:duration=10",
				"-filter_complex",
				"[0][1]concat",
				"-pix_fmt",
				"yuv420p",
			],
		);
		let Video {
			frames: seen,
			missing,
			length,
		} = super::video(&video).await.unwrap();
		assert_eq!((seen.len(), missing), (30, 0));
		assert!(
			length.abs_diff(Duration::from_secs(30)) < FRAMES,
			"{length:?}"
		);
		let bright = seen.iter().filter(|frame| frame.data()[0] > 200).count();
		assert_eq!(bright, 10, "a third of the video is white");
	}

	#[tokio::test]
	async fn a_browser_recording_has_no_length_and_is_sampled_all_the_same() {
		let folder = Folder::new("browser");
		let video = folder.render(
			"live.webm",
			&[
				"-f",
				"lavfi",
				"-i",
				"testsrc=size=160x120:rate=15:duration=3",
				"-c:v",
				"libvpx",
				"-live",
				"1",
				"-f",
				"webm",
			],
		);
		let Video {
			frames: seen,
			missing,
			length,
		} = super::video(&video).await.unwrap();
		assert_eq!((seen.len(), missing), (30, 0));
		assert!(
			length.abs_diff(Duration::from_secs(3)) < FRAMES,
			"{length:?}"
		);
	}

	#[test]
	fn each_part_of_a_video_gives_one_frame_of_its_own() {
		let evenly = |frames: u32, rate: f64| {
			(0..frames)
				.map(|frame| 7.5 + f64::from(frame) / rate)
				.collect::<Vec<_>>()
		};
		for frames in [30, 31, 44, 45, 59, 61, 900] {
			let times = evenly(frames, 15.0);
			let seen = sample(&times).into_iter().flatten().collect::<Vec<_>>();
			assert_eq!(seen.len(), 30, "{frames} frames");
			assert!(seen.is_sorted_by(|a, b| a < b), "{frames} frames");
		}
		for frames in [1, 2, 10, 29] {
			let seen = sample(&evenly(frames, 2.0));
			assert_eq!(seen.len(), 30);
			let seen = seen.into_iter().flatten().collect::<Vec<_>>();
			assert_eq!(seen.len(), frames as usize);
			assert!(seen.is_sorted_by(|a, b| a < b), "{frames} frames");
		}
		assert_eq!(sample(&[]), []);

		// Half a minute of one picture, then a burst. The burst is one moment.
		let mut burst = vec![0.0];
		burst.extend(evenly(29, 60.0).iter().map(|time| time + 22.5));
		assert_eq!(sample(&burst).iter().flatten().count(), 2);
	}

	#[test]
	fn a_packet_that_is_never_shown_has_no_time() {
		assert_eq!(shown_at("1.500000,K__"), Some(1.5));
		assert_eq!(shown_at("1.500000,__,3x3displaymatrix"), Some(1.5));
		assert_eq!(shown_at("-0.040000,_D_"), None);
		assert_eq!(shown_at("N/A,K__"), None);
		assert_eq!(shown_at("inf,K__"), None);
		assert_eq!(shown_at(""), None);
	}

	/// Each picture of the test pattern differs from the one before, so equal
	/// ones would be the same frame read twice.
	#[tokio::test]
	async fn no_frame_of_a_slow_video_counts_twice() {
		let folder = Folder::new("slow");
		for (name, format, options) in [
			("slow.mp4", "libx264", ["-bf", "2"]),
			("slow.webm", "libvpx", ["-g", "250"]),
		] {
			let video = folder.render(
				name,
				&[
					"-f",
					"lavfi",
					"-i",
					"testsrc2=size=320x240:rate=2:duration=6",
					"-c:v",
					format,
					options[0],
					options[1],
					"-pix_fmt",
					"yuv420p",
					// Not every file starts at zero.
					"-output_ts_offset",
					"1.7",
				],
			);
			let seen = super::video(&video).await.unwrap();
			assert_eq!((seen.frames.len(), seen.missing), (12, 18), "{name}");
			for pair in seen.frames.windows(2) {
				assert_ne!(pair[0].data(), pair[1].data(), "{name}");
			}
		}
	}

	/// A file can hold a short plain track beside a long, larger one. Judging
	/// one and measuring the other would let the second stand in for the first.
	#[tokio::test]
	async fn the_track_that_is_measured_is_the_track_that_is_judged() {
		let folder = Folder::new("tracks");
		let two = folder.render(
			"two.mp4",
			&[
				"-f",
				"lavfi",
				"-i",
				"color=black:size=160x120:rate=15:duration=2",
				"-f",
				"lavfi",
				"-i",
				"color=white:size=640x480:rate=15:duration=8",
				"-map",
				"0:v",
				"-map",
				"1:v",
				"-pix_fmt",
				"yuv420p",
			],
		);
		let Video {
			frames: seen,
			length,
			..
		} = super::video(&two).await.unwrap();
		assert!(
			length.abs_diff(Duration::from_secs(2)) < FRAMES,
			"{length:?}"
		);
		assert!(seen.iter().all(|frame| size(frame) == (160, 120)));
		assert!(seen.iter().all(|frame| frame.data()[0] < 50));
	}

	#[tokio::test]
	async fn frames_keep_their_shape_and_stand_upright() {
		let folder = Folder::new("upright");
		let wide = folder.render(
			"wide.mp4",
			&["-f", "lavfi", "-i", PATTERN, "-pix_fmt", "yuv420p"],
		);
		assert_eq!(
			size(&super::video(&wide).await.unwrap().frames[0]),
			(640, 360)
		);

		// A phone held upright stores a sideways picture and a note to turn it.
		let turned = folder.render(
			"turned.mp4",
			&[
				"-display_rotation",
				"90",
				"-i",
				wide.to_str().unwrap(),
				"-c",
				"copy",
			],
		);
		assert_eq!(
			size(&super::video(&turned).await.unwrap().frames[0]),
			(360, 640)
		);

		let small = folder.render(
			"small.png",
			&[
				"-f",
				"lavfi",
				"-i",
				"testsrc=size=200x100:rate=1:duration=1",
				"-frames:v",
				"1",
			],
		);
		let photo = photo(&small).await.unwrap();
		assert_eq!(size(&photo), (200, 100), "a small photo is not enlarged");
	}

	#[tokio::test]
	async fn sound_is_mono_at_the_models_rate_and_knows_when_it_is_too_long() {
		let folder = Folder::new("sound");
		let short = folder.render(
			"short.wav",
			&[
				"-f",
				"lavfi",
				"-i",
				"sine=frequency=440:sample_rate=44100:duration=2",
				"-ac",
				"2",
			],
		);
		let (samples, length) = audio(&short).await.unwrap();
		assert_eq!((samples.len(), length.as_secs()), (32_000, 2));

		let long = folder.render(
			"long.m4a",
			&[
				"-f",
				"lavfi",
				"-i",
				"sine=frequency=440:sample_rate=16000:duration=310",
			],
		);
		let (samples, length) = audio(&long).await.unwrap();
		assert_eq!((samples.len(), length.as_secs()), (302 * 16_000, 302));
	}

	#[tokio::test]
	async fn a_file_that_is_not_media_or_points_elsewhere_is_never_judged() {
		let folder = Folder::new("hostile");
		let junk = folder.0.join("junk.mp4");
		std::fs::write(&junk, b"not a video").unwrap();
		assert_eq!(video(&junk).await, Err(Unavailable::MediaDecode));
		assert_eq!(photo(&junk).await, Err(Unavailable::MediaDecode));
		assert_eq!(audio(&junk).await, Err(Unavailable::MediaDecode));

		// A playlist would have the decoder fetch whatever address it names.
		let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
		listener.set_nonblocking(true).unwrap();
		let playlist = folder.0.join("list.m3u8");
		let address = listener.local_addr().unwrap();
		std::fs::write(
			&playlist,
			format!("#EXTM3U\n#EXTINF:1,\nhttp://{address}/secret.ts\n#EXT-X-ENDLIST\n"),
		)
		.unwrap();
		assert!(video(&playlist).await.is_err());
		assert!(photo(&playlist).await.is_err());
		assert!(listener.accept().is_err(), "the decoder called out");
	}

	#[tokio::test]
	async fn a_decoder_is_stopped_when_it_writes_too_much_or_takes_too_long() {
		let folder = Folder::new("limits");
		let sound = folder.render(
			"tone.wav",
			&["-f", "lavfi", "-i", "sine=frequency=440:duration=1"],
		);
		let mut arguments = input(&sound);
		arguments.extend(["-f", "f32le", "pipe:1"].map(OsStr::new));
		let soon = Instant::now() + RUN_LIMIT;
		assert_eq!(
			run("ffmpeg", &arguments, 100, soon).await,
			Err(Unavailable::MediaDecode)
		);
		assert_eq!(
			run("sleep", &[OsStr::new("30")], 100, Instant::now()).await,
			Err(Unavailable::MediaDecode)
		);
		assert_eq!(
			run("verily-no-such-decoder", &[], 100, soon).await,
			Err(Unavailable::Decoder)
		);
	}
}
