//! Streams Android Emulator frames from its local, authenticated gRPC service.
//! The AppKit helper reads RGBA frames from this process over a pipe.

use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::Duration;

use prost::Message;
use tonic::client::Grpc;
use tonic::metadata::MetadataValue;
use tonic::transport::Endpoint;
use tonic::{Request, codegen::http::uri::PathAndQuery};
use tonic_prost::ProstCodec;

// Subset of the SDK's emulator_controller.proto. Tags match the wire format.
#[derive(Clone, Message)]
struct ImageFormat {
    #[prost(int32, tag = "1")]
    format: i32,
    #[prost(uint32, tag = "3")]
    width: u32,
    #[prost(uint32, tag = "4")]
    height: u32,
}

#[derive(Clone, Message)]
struct Image {
    #[prost(message, optional, tag = "1")]
    format: Option<ImageFormat>,
    #[prost(uint32, tag = "2")]
    width: u32,
    #[prost(uint32, tag = "3")]
    height: u32,
    #[prost(bytes = "bytes", tag = "4")]
    pixels: prost::bytes::Bytes,
}

const RGBA8888: i32 = 1;
const MAX_FRAME: usize = 64 * 1024 * 1024;
const STREAM_SCREENSHOT: &str = "/android.emulation.control.EmulatorController/streamScreenshot";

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
        let dial = Endpoint::from_shared(format!("http://127.0.0.1:{}", self.port))?
            .connect_timeout(Duration::from_secs(2))
            .http2_adaptive_window(true);
        let mut grpc = Grpc::new(dial.connect().await?).max_decoding_message_size(MAX_FRAME + 4096);
        let mut request = Request::new(ImageFormat {
            format: RGBA8888,
            width: 0,
            height: 0,
        });
        let mut authorization = MetadataValue::try_from(format!("Bearer {}", self.token))?;
        authorization.set_sensitive(true);
        request
            .metadata_mut()
            .insert("authorization", authorization);
        let path = PathAndQuery::from_static(STREAM_SCREENSHOT);
        let mut frames = tokio::time::timeout(Duration::from_secs(3), async {
            grpc.ready().await?;
            grpc.server_streaming(request, path, ProstCodec::<ImageFormat, Image>::default())
                .await
                .map_err(Box::<dyn std::error::Error>::from)
        })
        .await??
        .into_inner();

        let mut output = io::stdout().lock();
        while let Some(frame) = frames.message().await? {
            if let Err(error) = frame.write(&mut output) {
                if error.kind() == io::ErrorKind::BrokenPipe {
                    return Ok(());
                }
                return Err(error.into());
            }
        }
        Ok(())
    }
}

impl Image {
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
            pixels: prost::bytes::Bytes::from_static(&[1, 2, 3, 255, 4, 5, 6, 255]),
            ..Image::default()
        };
        let mut bytes = Vec::new();
        frame.write(&mut bytes).unwrap();
        assert_eq!(bytes, [2, 0, 0, 0, 1, 0, 0, 0, 1, 2, 3, 255, 4, 5, 6, 255]);
        frame.format.as_mut().unwrap().width = 9;
        assert!(frame.write(&mut Vec::new()).is_err());
    }
}
