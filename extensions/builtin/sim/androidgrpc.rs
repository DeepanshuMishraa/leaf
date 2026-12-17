//! Streams Android Emulator frames from its local, authenticated gRPC service.
//! The AppKit helper reads RGBA frames from this process over a pipe.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use bytes::Bytes;
use tokio::net::TcpStream;

// Subset of the SDK's emulator_controller.proto. Tags match the wire format.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ImageFormat {
    format: i32,
    width: u32,
    height: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Image {
    format: Option<ImageFormat>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
}

const RGBA8888: i32 = 1;
const MAX_FRAME: usize = 64 * 1024 * 1024;
const STREAM_SCREENSHOT: &str = "/android.emulation.control.EmulatorController/streamScreenshot";
/// gRPC length-prefixed frame for `ImageFormat { format: RGBA8888, width: 0, height: 0 }`:
/// flag=0 (uncompressed), length=2, field 1 varint = 1 (`0x08 0x01`).
const REQUEST_FRAME: [u8; 7] = [0, 0, 0, 0, 2, 0x08, RGBA8888 as u8];

struct Service {
    port: u16,
    token: String,
}

impl Service {
    fn from_discovery(serial: &str, avd: &str) -> Option<Self> {
        let console = serial.strip_prefix("emulator-")?.parse::<u16>().ok()?;
        let home = PathBuf::from(std::env::var_os("HOME")?);
        let dir = home.join("Library/Caches/TemporaryItems/avd/running");
        std::fs::read_dir(dir).ok()?.flatten().find_map(|entry| {
            let name = entry.file_name();
            let pid = name
                .to_str()?
                .strip_prefix("pid_")?
                .strip_suffix(".ini")?
                .parse::<i32>()
                .ok()?;
            if pid <= 0 || unsafe { libc::kill(pid, 0) } != 0 {
                return None;
            }
            Self::parse(&std::fs::read_to_string(entry.path()).ok()?, console, avd)
        })
    }

    fn parse(discovery: &str, console: u16, avd: &str) -> Option<Self> {
        let field = |key| {
            discovery
                .lines()
                .filter_map(|line| line.split_once('='))
                .find_map(|(name, value)| (name.trim() == key).then_some(value.trim()))
        };
        if field("port.serial")?.parse::<u16>().ok()? != console || field("avd.name")? != avd {
            return None;
        }
        let port = field("grpc.port")?.parse().ok()?;
        let token = field("grpc.token")?;
        if port == 0 || token.is_empty() {
            return None;
        }
        Some(Self {
            port,
            token: token.into(),
        })
    }

    async fn stream(self) -> Result<(), Box<dyn std::error::Error>> {
        let tcp = tokio::time::timeout(
            Duration::from_secs(2),
            TcpStream::connect(("127.0.0.1", self.port)),
        )
        .await??;
        let _ = tcp.set_nodelay(true);

        let (client, connection) = h2::client::Builder::new()
            .initial_window_size(16 * 1024 * 1024)
            .initial_connection_window_size(32 * 1024 * 1024)
            .handshake::<_, Bytes>(tcp)
            .await?;
        tokio::spawn(async move {
            let _ = connection.await;
        });

        let mut client = client.ready().await?;
        let request = http::Request::builder()
            .method(http::Method::POST)
            .uri(format!("http://127.0.0.1:{}{STREAM_SCREENSHOT}", self.port))
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .header("authorization", format!("Bearer {}", self.token))
            .body(())?;

        let (response, mut send_stream) = client.send_request(request, false)?;
        send_stream.send_data(Bytes::from_static(&REQUEST_FRAME), true)?;

        let response = tokio::time::timeout(Duration::from_secs(3), response).await??;
        if response.status() != http::StatusCode::OK {
            return Err(format!("gRPC returned HTTP {}", response.status()).into());
        }
        if response.headers().contains_key("grpc-status") {
            check_grpc_status(response.headers())?;
            if response.body().is_end_stream() {
                return Ok(());
            }
        }

        let mut body = response.into_body();
        let mut buffer = Vec::new();
        let mut output = io::stdout().lock();

        while let Some(chunk) = body.data().await {
            let chunk = chunk?;
            let _ = body.flow_control().release_capacity(chunk.len());
            buffer.extend_from_slice(&chunk);

            while let Some(payload) = take_grpc_frame(&mut buffer)? {
                let frame = Image::decode(&payload)?;
                if let Err(error) = frame.write(&mut output) {
                    if error.kind() == io::ErrorKind::BrokenPipe {
                        return Ok(());
                    }
                    return Err(error.into());
                }
            }
        }
        if !buffer.is_empty() {
            return Err(
                io::Error::new(io::ErrorKind::UnexpectedEof, "truncated gRPC frame").into(),
            );
        }
        let trailers = body.trailers().await?.ok_or("missing gRPC trailers")?;
        check_grpc_status(&trailers)
    }
}

fn check_grpc_status(headers: &http::HeaderMap) -> Result<(), Box<dyn std::error::Error>> {
    let status = headers
        .get("grpc-status")
        .ok_or("missing grpc-status")?
        .to_str()?;
    if status != "0" {
        let message = headers
            .get("grpc-message")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("request failed");
        return Err(format!("gRPC status {status}: {message}").into());
    }
    Ok(())
}

fn take_grpc_frame(buffer: &mut Vec<u8>) -> io::Result<Option<Vec<u8>>> {
    if buffer.len() < 5 {
        return Ok(None);
    }
    let compressed = buffer[0];
    if compressed != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "compressed gRPC frames are unsupported",
        ));
    }
    let len = u32::from_be_bytes([buffer[1], buffer[2], buffer[3], buffer[4]]) as usize;
    if len > MAX_FRAME + 4096 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "gRPC frame exceeds maximum size",
        ));
    }
    if buffer.len() < 5 + len {
        return Ok(None);
    }
    let payload = buffer[5..5 + len].to_vec();
    buffer.drain(..5 + len);
    Ok(Some(payload))
}

fn read_varint(bytes: &mut &[u8]) -> io::Result<u64> {
    let mut value = 0u64;
    let mut shift = 0u32;
    while let Some((&byte, rest)) = bytes.split_first() {
        *bytes = rest;
        if shift == 63 && byte > 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "varint overflow",
            ));
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
    Err(io::Error::new(
        io::ErrorKind::UnexpectedEof,
        "truncated varint",
    ))
}

fn read_bytes<'a>(bytes: &mut &'a [u8]) -> io::Result<&'a [u8]> {
    let len = read_varint(bytes)? as usize;
    if bytes.len() < len {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "truncated length-delimited field",
        ));
    }
    let (head, rest) = bytes.split_at(len);
    *bytes = rest;
    Ok(head)
}

fn skip_field(wire_type: u64, bytes: &mut &[u8]) -> io::Result<()> {
    match wire_type {
        0 => {
            read_varint(bytes)?;
            Ok(())
        }
        1 => {
            if bytes.len() < 8 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated fixed64",
                ));
            }
            *bytes = &bytes[8..];
            Ok(())
        }
        2 => {
            read_bytes(bytes)?;
            Ok(())
        }
        5 => {
            if bytes.len() < 4 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated fixed32",
                ));
            }
            *bytes = &bytes[4..];
            Ok(())
        }
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "unsupported protobuf wire type",
        )),
    }
}

impl ImageFormat {
    fn decode(mut bytes: &[u8]) -> io::Result<Self> {
        let mut out = Self::default();
        while !bytes.is_empty() {
            let tag = read_varint(&mut bytes)?;
            let field = tag >> 3;
            let wire_type = tag & 0x7;
            match (field, wire_type) {
                (1, 0) => out.format = read_varint(&mut bytes)? as i32,
                (3, 0) => out.width = read_varint(&mut bytes)? as u32,
                (4, 0) => out.height = read_varint(&mut bytes)? as u32,
                _ => skip_field(wire_type, &mut bytes)?,
            }
        }
        Ok(out)
    }
}

impl Image {
    fn decode(mut bytes: &[u8]) -> io::Result<Self> {
        let mut out = Self::default();
        while !bytes.is_empty() {
            let tag = read_varint(&mut bytes)?;
            let field = tag >> 3;
            let wire_type = tag & 0x7;
            match (field, wire_type) {
                (1, 2) => {
                    let nested = read_bytes(&mut bytes)?;
                    out.format = Some(ImageFormat::decode(nested)?);
                }
                (2, 0) => out.width = read_varint(&mut bytes)? as u32,
                (3, 0) => out.height = read_varint(&mut bytes)? as u32,
                (4, 2) => out.pixels = read_bytes(&mut bytes)?.to_vec(),
                _ => skip_field(wire_type, &mut bytes)?,
            }
        }
        Ok(out)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if self.pixels.is_empty() {
            return Ok(());
        }
        let (width, height) = match &self.format {
            Some(format) if format.format == RGBA8888 => (format.width, format.height),
            Some(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "unexpected pixel format",
                ));
            }
            None => (self.width, self.height),
        };
        let length = u64::from(width) * u64::from(height) * 4;
        if width == 0
            || height == 0
            || width > 8192
            || height > 8192
            || length > MAX_FRAME as u64
            || length != self.pixels.len() as u64
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid screenshot dimensions",
            ));
        }
        output.write_all(&width.to_le_bytes())?;
        output.write_all(&height.to_le_bytes())?;
        output.write_all(&self.pixels)?;
        output.flush()
    }
}

pub fn frames(avd: &str) -> Result<(), String> {
    let serial =
        std::env::var("LEAF_SIM_ANDROID_SERIAL").map_err(|_| "no Android emulator serial")?;
    let service = Service::from_discovery(&serial, avd)
        .ok_or("the Android Emulator did not advertise an authenticated gRPC endpoint")?;
    // The pane holds the writing end. EOF also stops an idle stream if the
    // pane is killed before it can terminate its subprocess.
    std::thread::spawn(|| {
        let _ = io::stdin().read(&mut [0]);
        std::process::exit(0);
    });
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?
        .block_on(service.stream())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_response(
        initial: bool,
        chunks: &[&'static [u8]],
        status: Option<&'static str>,
    ) -> Result<(), String> {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
                    .await
                    .unwrap();
                let port = listener.local_addr().unwrap().port();
                let chunks = chunks.to_vec();
                tokio::spawn(async move {
                    let (socket, _) = listener.accept().await.unwrap();
                    let mut server = h2::server::handshake(socket).await.unwrap();
                    let (_request, mut reply) = server.accept().await.unwrap().unwrap();
                    let mut headers = http::HeaderMap::new();
                    if let Some(status) = status {
                        headers.insert("grpc-status", http::HeaderValue::from_static(status));
                    }
                    let mut response = http::Response::new(());
                    if initial {
                        *response.headers_mut() = headers;
                        reply.send_response(response, true).unwrap();
                    } else {
                        let mut stream = reply.send_response(response, false).unwrap();
                        for chunk in chunks {
                            stream.send_data(Bytes::from_static(chunk), false).unwrap();
                        }
                        stream.send_trailers(headers).unwrap();
                    }
                    let _ = server.accept().await;
                });
                Service {
                    port,
                    token: "test".into(),
                }
                .stream()
                .await
                .map_err(|e| e.to_string())
            })
    }

    #[test]
    fn http_success_still_requires_a_successful_grpc_status() {
        for initial in [true, false] {
            assert!(
                stream_response(initial, &[], Some("16"))
                    .unwrap_err()
                    .contains("status 16")
            );
            stream_response(initial, &[], Some("0")).unwrap();
        }
        assert!(stream_response(false, &[], None).is_err());
    }

    #[test]
    fn frames_can_span_chunks_but_not_the_end_of_the_stream() {
        let partial = &[0, 0, 0, 0, 2, 8];
        stream_response(false, &[partial, &[1]], Some("0")).unwrap();
        for bytes in [&partial[..3], &partial[..]] {
            assert!(
                stream_response(false, &[bytes], Some("0"))
                    .unwrap_err()
                    .contains("truncated gRPC frame")
            );
        }
    }

    #[test]
    fn discovery_requires_matching_avd_serial_and_token() {
        let discovery = "port.serial=5554\navd.name=Pixel_9\ngrpc.port=8554\ngrpc.token=test\n";
        assert_eq!(
            Service::parse(discovery, 5554, "Pixel_9").unwrap().port,
            8554
        );
        assert!(Service::parse(discovery, 5556, "Pixel_9").is_none());
        assert!(Service::parse(discovery, 5554, "Pixel_8").is_none());
        assert!(
            Service::parse(discovery.replace("=test", "=").as_str(), 5554, "Pixel_9").is_none()
        );
    }

    #[test]
    fn writes_a_frame_with_little_endian_dimensions_and_rgba_pixels() {
        let mut frame = Image {
            format: Some(ImageFormat {
                format: RGBA8888,
                width: 2,
                height: 1,
            }),
            pixels: vec![1, 2, 3, 255, 4, 5, 6, 255],
            ..Image::default()
        };
        let mut bytes = Vec::new();
        frame.write(&mut bytes).unwrap();
        assert_eq!(bytes, [2, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3, 255, 4, 5, 6, 255]);
        frame.format.as_mut().unwrap().width = 9;
        assert!(frame.write(&mut Vec::new()).is_err());
    }

    #[test]
    fn only_one_payload_bit_fits_in_the_tenth_varint_byte() {
        let mut bytes = [0xff; 10];
        for (last, expected) in [(0, u64::MAX >> 1), (1, u64::MAX)] {
            bytes[9] = last;
            assert_eq!(read_varint(&mut &bytes[..]).unwrap(), expected);
        }
        for last in [2, 0x80, 0xff] {
            bytes[9] = last;
            assert_eq!(
                read_varint(&mut &bytes[..]).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
        }
        let mut format = [0x80; 11];
        format[0] = 0x08;
        format[1] = 0x81;
        format[10] = 2;
        assert!(ImageFormat::decode(&format).is_err());
    }

    #[test]
    fn decodes_protobuf_image_and_grpc_frame() {
        // ImageFormat { format: 1, width: 2, height: 1 } -> 08 01 18 02 20 01
        // Image { format: ..., pixels: [1,2,3,255, 4,5,6,255] }
        let fmt = [0x08, 0x01, 0x18, 0x02, 0x20, 0x01];
        let pixels = [1, 2, 3, 255, 4, 5, 6, 255];
        let mut msg = Vec::new();
        msg.push(0x0a); // field 1, length-delimited
        msg.push(fmt.len() as u8);
        msg.extend_from_slice(&fmt);
        msg.push(0x22); // field 4, length-delimited
        msg.push(pixels.len() as u8);
        msg.extend_from_slice(&pixels);

        let mut wire = Vec::new();
        wire.push(0);
        wire.extend_from_slice(&(msg.len() as u32).to_be_bytes());
        wire.extend_from_slice(&msg);

        let payload = take_grpc_frame(&mut wire).unwrap().unwrap();
        assert!(wire.is_empty());
        let decoded = Image::decode(&payload).unwrap();
        assert_eq!(
            decoded,
            Image {
                format: Some(ImageFormat {
                    format: RGBA8888,
                    width: 2,
                    height: 1,
                }),
                width: 0,
                height: 0,
                pixels: pixels.to_vec(),
            }
        );
    }
}
