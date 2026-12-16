//! A linked Office document in a modular reader. The Office provider keeps the
//! parsed file and renders pages on demand. Only Reader owns the terminal.

use std::cell::{Cell, RefCell};
use std::io::{self, BufRead, BufReader, PipeReader, PipeWriter, Read, Write};
use std::path::Path;
use std::process::{Child, ExitCode};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use image::RgbaImage;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::doc::{self, Doc, Look, Source};

const MAX_JSON: u64 = 16 << 20;
const MAX_PIXELS: u32 = 64 << 20;
const MAX_PAGES: usize = 1_000_000;
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Serialize, Deserialize)]
enum Opening {
    OfficeV1 { title: String, pages: usize },
    Failed(String),
}

#[derive(Serialize, Deserialize)]
enum Request {
    Page { index: usize, original: bool },
    Size(String),
    IsPage(String),
    Decode(String, u32),
}

fn send(out: &mut impl Write, value: impl Serialize) -> io::Result<()> {
    serde_json::to_writer(&mut *out, &value)?;
    out.write_all(b"\n")?;
    out.flush()
}

fn receive<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<T> {
    let mut line = Vec::new();
    input.take(MAX_JSON).read_until(b'\n', &mut line)?;
    if !line.ends_with(b"\n") {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(serde_json::from_slice(&line)?)
}

fn read_image(input: &mut impl BufRead) -> io::Result<Option<RgbaImage>> {
    let Some((w, h)) = receive::<Option<(u32, u32)>>(input)? else {
        return Ok(None);
    };
    if !(1..=MAX_PIXELS).contains(&w.saturating_mul(h)) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut image = RgbaImage::new(w, h);
    input.read_exact(image.as_mut())?;
    Ok(Some(image))
}

pub(crate) fn serve_office(loaded: Result<Doc, String>) -> ExitCode {
    serve(loaded, io::stdin().lock(), io::stdout().lock()).unwrap_or(ExitCode::FAILURE)
}

fn serve(
    loaded: Result<Doc, String>,
    mut input: impl BufRead,
    mut out: impl Write,
) -> io::Result<ExitCode> {
    let doc = match loaded {
        Ok(doc) => doc,
        Err(why) => {
            send(&mut out, Opening::Failed(why))?;
            return Ok(ExitCode::FAILURE);
        }
    };
    let pages = doc.pages();
    send(
        &mut out,
        Opening::OfficeV1 {
            title: doc.title,
            pages,
        },
    )?;
    let source = doc.source;
    while !input.fill_buf()?.is_empty() {
        match receive(&mut input)? {
            Request::Page { index, original } => {
                if index >= pages {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                source.set_look(if original {
                    Look::Original
                } else {
                    Look::Terminal
                });
                send(&mut out, source.page(index).as_ref())?;
            }
            Request::Size(id) => send(&mut out, source.image_size(&id))?,
            Request::IsPage(id) => send(&mut out, source.is_page(&id))?,
            Request::Decode(id, width) => {
                let image = source
                    .decode(&id, width)
                    .filter(|image| image.width().saturating_mul(image.height()) <= MAX_PIXELS);
                send(&mut out, image.as_ref().map(RgbaImage::dimensions))?;
                if let Some(image) = image {
                    out.write_all(image.as_raw())?;
                    out.flush()?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

struct Pipes {
    requests: PipeWriter,
    replies: BufReader<PipeReader>,
}

impl Pipes {
    fn request<T: DeserializeOwned>(&mut self, request: Request) -> io::Result<T> {
        send(&mut self.requests, request)?;
        receive(&mut self.replies)
    }
}

type Query = Box<dyn FnOnce(&mut Pipes) + Send>;

struct Provider {
    child: Option<Child>,
    queries: mpsc::Sender<Query>,
}

impl Drop for Provider {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Provider {
    fn start(path: &Path) -> io::Result<Self> {
        let (input, requests) = io::pipe()?;
        let (replies, output) = io::pipe()?;
        #[cfg(not(test))]
        let child = Some(
            std::process::Command::new(crate::executable()?)
                .arg("--reader-office")
                .arg(path)
                .stdin(input)
                .stdout(output)
                .stderr(std::process::Stdio::null())
                .spawn()?,
        );
        #[cfg(test)]
        let child = tests::start(path, input, output);
        let (queries, rx) = mpsc::channel();
        let provider = Self { child, queries };
        std::thread::Builder::new().spawn(move || {
            let mut pipes = Pipes {
                requests,
                replies: BufReader::new(replies),
            };
            for query in rx {
                query(&mut pipes);
            }
        })?;
        Ok(provider)
    }
}

struct Office {
    provider: RefCell<Option<Provider>>,
    look: Cell<Look>,
}

pub(super) fn open(path: &Path) -> Result<Doc, String> {
    let stamp = doc::stamp(path);
    let provider = Provider::start(path)
        .map_err(|e| format!("couldn't start Office for {} ({e})", path.display()))?;
    let source = Office {
        provider: RefCell::new(Some(provider)),
        look: Cell::new(Look::Original),
    };
    match source.read(|pipes| receive(&mut pipes.replies)) {
        Some(Opening::Failed(why)) => Err(why),
        Some(Opening::OfficeV1 { title, pages }) if (1..=MAX_PAGES).contains(&pages) => {
            if stamp.is_none() || doc::stamp(path) != stamp {
                return Err(format!(
                    "{} changed while opening. Try again.",
                    path.display()
                ));
            }
            Ok(Doc {
                title,
                page_count: Some(pages),
                bookmarks: Vec::new(),
                source: Box::new(source),
            })
        }
        _ => Err(format!(
            "couldn't open {}. Check `leaf extension info office`.",
            path.display()
        )),
    }
}

impl Office {
    fn read<T: Send + 'static>(
        &self,
        query: impl FnOnce(&mut Pipes) -> io::Result<T> + Send + 'static,
    ) -> Option<T> {
        let mut provider = self.provider.borrow_mut();
        let (tx, rx) = mpsc::channel();
        let run: Query = Box::new(move |pipes| {
            let _ = tx.send(query(pipes));
        });
        if provider.as_ref()?.queries.send(run).is_ok()
            && let Ok(Ok(value)) = rx.recv_timeout(TIMEOUT)
        {
            return Some(value);
        }
        provider.take();
        None
    }
}

impl Source for Office {
    fn page(&self, index: usize) -> Rc<str> {
        let original = self.look.get() == Look::Original;
        self.read::<String>(move |pipes| pipes.request(Request::Page { index, original }))
            .unwrap_or_else(|| "The Office extension stopped. Reopen this file.".into())
            .into()
    }

    fn image_size(&self, id: &str) -> Option<(u32, u32)> {
        let request = Request::Size(id.into());
        self.read(move |pipes| pipes.request(request)).flatten()
    }

    fn is_page(&self, id: &str) -> bool {
        let request = Request::IsPage(id.into());
        self.read(move |pipes| pipes.request(request))
            .unwrap_or(false)
    }

    fn decode(&self, id: &str, width: u32) -> Option<RgbaImage> {
        let request = Request::Decode(id.into(), width);
        self.read(move |pipes| {
            send(&mut pipes.requests, request)?;
            read_image(&mut pipes.replies)
        })
        .flatten()
    }

    fn look(&self) -> Option<Look> {
        Some(self.look.get())
    }

    fn set_look(&self, look: Look) {
        self.look.set(look);
    }

    fn stale(&self) -> bool {
        self.provider.borrow().is_none()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn start(path: &Path, input: PipeReader, output: PipeWriter) -> Option<Child> {
        let path = path.to_owned();
        std::thread::spawn(move || {
            let _ = serve(crate::office::open(&path), BufReader::new(input), output);
        });
        None
    }

    #[test]
    fn an_empty_or_partial_provider_reply_is_not_a_successful_open() {
        for mut reply in [
            b"".as_slice(),
            b"success\n",
            b"{\"OfficeV1\":{\"title\":\"report\",\"pages\":1}}",
            b"{\"OfficeV0\":{\"title\":\"report\",\"pages\":1}}\n",
        ] {
            assert!(receive::<Opening>(&mut reply).is_err());
        }
    }

    #[test]
    fn missing_images_are_distinct_from_truncated_or_oversized_pixel_data() {
        assert!(read_image(&mut b"null\n".as_slice()).unwrap().is_none());
        for mut reply in [
            b"[1,1]\nabc".as_slice(),
            b"[0,1]\n",
            b"[4294967295,4294967295]\n",
        ] {
            assert!(read_image(&mut reply).is_err());
        }
    }
}
