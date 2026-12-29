//! A provider for tests, on a loopback port of its own.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};

/// Answers each request with a status and a JSON body that `answer` picks from
/// its path and body. Returns the origin to call.
pub(crate) fn serve(answer: impl Fn(&str, &str) -> (u16, String) + Send + 'static) -> String {
	let listener = TcpListener::bind("127.0.0.1:0").unwrap();
	let origin = format!("http://{}", listener.local_addr().unwrap());
	std::thread::spawn(move || {
		for stream in listener.incoming() {
			// A client may close a connection that it doesn't need.
			let _ = stream.and_then(|stream| exchange(stream, &answer));
		}
	});
	origin
}

fn exchange(
	stream: TcpStream,
	answer: &impl Fn(&str, &str) -> (u16, String),
) -> std::io::Result<()> {
	let mut reader = BufReader::new(stream);
	let mut line = String::new();
	reader.read_line(&mut line)?;
	let path = line.split(' ').nth(1).unwrap_or_default().to_owned();
	let mut length = 0;
	loop {
		line.clear();
		if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
			break;
		}
		if let Some((name, value)) = line.split_once(':')
			&& name.eq_ignore_ascii_case("content-length")
		{
			length = value.trim().parse().unwrap_or(0);
		}
	}
	let mut body = vec![0; length];
	reader.read_exact(&mut body)?;
	let (status, answer) = answer(&path, &String::from_utf8_lossy(&body));
	write!(
		reader.get_mut(),
		"HTTP/1.1 {status} Status\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
		answer.len()
	)
}
