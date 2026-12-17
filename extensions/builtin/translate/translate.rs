//! Reader translation. The `[translate]` table selects a command or a chat
//! completions API. Translation runs in the background, one chunk at a time
//! per worker, and stays in memory while the document is open.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::io;
use std::ops::Range;
use std::process::Stdio;
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// How the reader shows a page.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    #[default]
    Original,
    /// The translation in place of the original.
    Translated,
    /// Each block of the original, then its translation.
    Both,
}

impl Mode {
    /// The mode after this one, going round.
    pub fn next(self) -> Mode {
        match self {
            Mode::Original => Mode::Translated,
            Mode::Translated => Mode::Both,
            Mode::Both => Mode::Original,
        }
    }
}

const DEFAULT_URL: &str = "https://api.openai.com/v1";
/// A chunk is short, so a reply that takes longer than this has stalled.
const CHUNK_TIMEOUT: Duration = Duration::from_secs(120);

/// What does the translating: `[translate] engine`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EngineKind {
    /// The program in `command`.
    #[default]
    Cmd,
    /// A chat completions API, at `url`.
    OpenaiCompatible,
}

/// What `leaf config translate` prints under the path of `config.toml`.
pub const EXAMPLE: &str = r#"# An OpenAI-compatible chat completions API
[translate]
engine = "openai-compatible"
to = "Traditional Chinese"        # the language to translate into
model = "gpt-4o-mini"
url = "https://api.openai.com/v1" # the default; Ollama: "http://localhost:11434/v1"
key = "$OPENAI_API_KEY"           # the key itself, or $NAME to read a variable; delete if not needed

# Or a command: markdown on stdin, translation on stdout
# [translate]
# to = "zh-TW"
# command = ["trans", "-b", ":{to}"]
"#;

/// The `[translate]` table. `to` is shared: a command can take it as `{to}`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub engine: EngineKind,
    /// The language to translate into, as a code or in words.
    pub to: Option<String>,
    /// For `cmd`: the program and its arguments. Markdown goes in on stdin, the translation comes out on stdout.
    pub command: Vec<String>,
    /// For `openai-compatible`: the model, and the API's base address, which `/chat/completions` is added to.
    pub model: Option<String>,
    pub url: String,
    /// The API key, or `$NAME` for the environment variable holding it. Left out for a server that needs none.
    pub key: Option<Secret>,
    /// The older way to name the variable, still read.
    pub key_env: Option<String>,
}

/// Text that debug output must not show.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl<'de> serde::Deserialize<'de> for Secret {
    /// The derived error would quote the value it refused.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)
            .map(Secret)
            .map_err(|_| serde::de::Error::custom("translate.key must be text in quotes"))
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("***")
    }
}

/// Where the API key comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Key {
    Env(String),
    Literal(Secret),
}

impl Key {
    /// `translate.key` or the older `translate.key_env`. Errors never show the value of `key`.
    fn from_settings(key: Option<&Secret>, key_env: Option<&str>) -> Result<Option<Key>, String> {
        match (key, key_env) {
            (Some(_), Some(_)) => {
                Err("translate.key and translate.key_env are both set. Keep `key`.".into())
            }
            (Some(Secret(key)), None) => match key.strip_prefix('$') {
                Some(name) if is_variable(name) => Ok(Some(Key::Env(name.to_owned()))),
                Some(_) => Err("translate.key starts with `$`, so the rest must be the name of an environment variable, such as \"$OPENAI_API_KEY\"".into()),
                None if key.is_empty() || key.contains(|c: char| c.is_whitespace() || c.is_control()) => {
                    Err("translate.key can't be empty or hold spaces. Leave it out for a server that needs no key.".into())
                }
                None => Ok(Some(Key::Literal(Secret(key.clone())))),
            },
            (None, Some(name)) => Ok(Some(Key::Env(name.to_owned()))),
            (None, None) => Ok(None),
        }
    }
}

fn is_variable(name: &str) -> bool {
    !name.starts_with(|c: char| c.is_ascii_digit())
        && !name.is_empty()
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            engine: EngineKind::default(),
            to: None,
            command: Vec::new(),
            model: None,
            url: DEFAULT_URL.to_owned(),
            key: None,
            key_env: None,
        }
    }
}

impl Settings {
    /// What these settings translate with, or what is wrong with them.
    pub fn engine(&self) -> Result<Engine, String> {
        let to = self
            .to
            .as_deref()
            .map(str::trim)
            .filter(|to| !to.is_empty());
        match self.engine {
            EngineKind::Cmd => {
                let ready = self
                    .command
                    .first()
                    .is_some_and(|program| !program.trim().is_empty());
                if !ready {
                    return Err("translate.command must start with the program to run, such as [\"trans\", \"-b\", \":{to}\"]".into());
                }
                if self.command.iter().any(|arg| arg.contains("{to}")) && to.is_none() {
                    return Err("translate.command uses {to}, so translate.to must say the language, such as to = \"zh-TW\"".into());
                }
                let to = to.unwrap_or_default();
                Ok(Engine::Command(
                    self.command
                        .iter()
                        .map(|arg| arg.replace("{to}", to))
                        .collect(),
                ))
            }
            EngineKind::OpenaiCompatible => {
                let (Some(to), Some(model)) = (to, self.model.as_deref()) else {
                    return Err("translate.engine is \"openai-compatible\", so translate.to and translate.model are needed, such as to = \"Traditional Chinese\" and model = \"gpt-4o-mini\"".into());
                };
                let api = Api {
                    to: to.to_owned(),
                    model: model.to_owned(),
                    url: self.url.clone(),
                    key: Key::from_settings(self.key.as_ref(), self.key_env.as_deref())?,
                };
                api.check()?;
                Ok(Engine::Api(api))
            }
        }
    }
}

/// A chat completions API that translates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Api {
    pub to: String,
    pub model: String,
    pub url: String,
    pub key: Option<Key>,
}

impl Api {
    pub fn check(&self) -> Result<(), String> {
        if self.to.trim().is_empty() || self.model.trim().is_empty() {
            return Err("translate.to and translate.model can't be empty".into());
        }
        let valid = url::Url::parse(&self.url)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.host().is_some());
        if !valid {
            return Err(format!(
                "translate.url must be an http or https address such as {DEFAULT_URL:?}; it is {:?}",
                self.url
            ));
        }
        if let Some(Key::Env(name)) = &self.key
            && (name.is_empty() || name.contains(|c: char| c.is_whitespace() || c == '='))
        {
            return Err(format!(
                "translate.key_env must be the name of an environment variable, such as \"OPENAI_API_KEY\"; it is {name:?}"
            ));
        }
        Ok(())
    }

    fn host(&self) -> String {
        url::Url::parse(&self.url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_owned))
            .unwrap_or_else(|| self.url.clone())
    }

    fn ask(&self, markdown: &str) -> Result<String, TranslateFailed> {
        static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                // The destination shown to the reader must be the one we contact.
                .max_redirects(0)
                .timeout_global(Some(CHUNK_TIMEOUT))
                .build()
                .into()
        });
        let host = self.host();
        let key = match &self.key {
            Some(Key::Literal(Secret(key))) => Some(key.clone()),
            Some(Key::Env(name)) => Some(
                std::env::var(name)
                    .ok()
                    .filter(|key| !key.trim().is_empty())
                    .ok_or_else(|| TranslateFailed::NoKey { name: name.clone() })?,
            ),
            None => None,
        };
        let body = serde_json::json!({
            "model": self.model,
            "temperature": 0,
            "messages": [
                {"role": "system", "content": format!(
                    "Translate the user's markdown into {}. Keep its structure: the same blocks \
                     separated by blank lines, and headings, lists, links, code and URLs as they are. \
                     Reply with the translation only.",
                    self.to
                )},
                {"role": "user", "content": markdown},
            ],
        })
        .to_string();
        let mut url = url::Url::parse(&self.url).map_err(|error| TranslateFailed::Network {
            host: host.clone(),
            cause: error.to_string(),
        })?;
        let mut segments = url
            .path_segments_mut()
            .map_err(|()| TranslateFailed::Network {
                host: host.clone(),
                cause: "the URL has no path".into(),
            })?;
        segments.pop_if_empty().extend(["chat", "completions"]);
        drop(segments);
        url.set_fragment(None);
        let mut request = AGENT
            .post(url.as_str())
            .header("user-agent", "leaf-reader (translate)")
            .header("content-type", "application/json");
        if let Some(key) = &key {
            request = request.header("authorization", &format!("Bearer {key}"));
        }
        let network = |cause: ureq::Error| TranslateFailed::Network {
            host: host.clone(),
            cause: cause.to_string(),
        };
        let mut response = request.send(body.as_str()).map_err(network)?;
        let status = response.status();
        let reply = response
            .body_mut()
            .with_config()
            .limit(TRANSLATION_OUTPUT_LIMIT)
            .read_to_string()
            .map_err(network)?;
        if !status.is_success() {
            // A service can quote the key back, and the reader shows its answer.
            // JSON is read before the key is looked for, so escapes can't hide it.
            let redact = |text: String| match &key {
                Some(key) => text.replace(key.as_str(), "***"),
                None => text,
            };
            let json = serde_json::from_str::<serde_json::Value>(&reply).ok();
            let message = json
                .as_ref()
                .and_then(|json| json["error"]["message"].as_str());
            let detail = match message {
                Some(message) => redact(message.to_owned()),
                None => redact(json.map_or(reply, |json| json.to_string()))
                    .chars()
                    .take(200)
                    .collect(),
            };
            return Err(TranslateFailed::Api {
                host,
                status: status.as_u16(),
                detail: detail.trim().to_owned(),
            });
        }
        completion(&host, &reply)
    }
}

fn completion(host: &str, reply: &str) -> Result<String, TranslateFailed> {
    let invalid = || TranslateFailed::Reply {
        host: host.to_owned(),
    };
    let json: serde_json::Value = serde_json::from_str(reply).map_err(|_| invalid())?;
    let choice = &json["choices"][0];
    if let Some(reason @ ("length" | "content_filter")) = choice["finish_reason"].as_str() {
        return Err(TranslateFailed::Incomplete {
            host: host.to_owned(),
            reason: reason.to_owned(),
        });
    }
    choice["message"]["content"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(invalid)
}

/// What translates a page, as the settings resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Engine {
    Command(Vec<String>),
    Api(Api),
}

impl Engine {
    /// The variable that should hold the API key, when it holds none.
    pub fn missing_key(&self, lookup: impl Fn(&str) -> Option<String>) -> Option<&str> {
        let Engine::Api(api) = self else {
            return None;
        };
        let Some(Key::Env(name)) = &api.key else {
            return None;
        };
        lookup(name)
            .is_none_or(|key| key.trim().is_empty())
            .then_some(name.as_str())
    }

    /// Where the page's text goes, for telling the reader.
    pub fn destination(&self) -> String {
        match self {
            Engine::Command(command) => command[0].clone(),
            Engine::Api(api) => url::Url::parse(&api.url)
                .map(|url| url.origin().ascii_serialization())
                .unwrap_or_else(|_| api.host()),
        }
    }

    /// Remember the effective destination without persisting command arguments or URLs.
    pub fn notice_key(&self) -> String {
        use sha2::{Digest, Sha256};
        let destination = match self {
            Engine::Command(args) => serde_json::json!(["command", args]),
            Engine::Api(api) => serde_json::json!(["api", api.url]),
        };
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD_NO_PAD
            .encode(Sha256::digest(destination.to_string().as_bytes()))
    }

    fn translate(&self, markdown: &str) -> Result<String, TranslateFailed> {
        match self {
            Engine::Command(command) => run(command, markdown),
            Engine::Api(api) => api.ask(markdown),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum TranslateFailed {
    #[error(
        "{name} isn't set, so there is no key for the translate API. Set it or put the key in `translate.key`, then reopen leaf"
    )]
    NoKey { name: String },
    #[error("{host} answered HTTP {status}: {detail}")]
    Api {
        host: String,
        status: u16,
        detail: String,
    },
    #[error("couldn't reach {host}: {cause}")]
    Network { host: String, cause: String },
    #[error("{host} answered with something that isn't a chat completion")]
    Reply { host: String },
    #[error("{host} returned an incomplete translation ({reason})")]
    Incomplete { host: String, reason: String },
    #[error("could not send the full chunk to {program}: {source}")]
    Input { program: String, source: io::Error },
    #[error("could not read {stream} from {program}: {source}")]
    Output {
        program: String,
        stream: &'static str,
        source: io::Error,
    },
    #[error("{program} exceeded the {limit} byte limit on {stream}")]
    OutputLimit {
        program: String,
        stream: &'static str,
        limit: u64,
    },
    #[error("could not start {program}: {source}")]
    Start { program: String, source: io::Error },
    #[error("{program} failed ({status}): {stderr}")]
    Exit {
        program: String,
        status: std::process::ExitStatus,
        stderr: String,
    },
    #[error("{program} timed out")]
    Timeout { program: String },
    #[error("the translator returned empty text")]
    Empty,
    #[error("the translation changed the list's item structure")]
    ListStructure,
    #[error("{program} answered with text that isn't UTF-8")]
    NotText { program: String },
}

/// Most characters sent to the command at once. A page is cut into chunks
/// of whole blocks about this long, so the first ones come back in seconds
/// instead of the whole page in a minute.
const CHUNK_CHARS: usize = 1200;
/// Commands running at once, across every page, so a reader scrolling
/// through many pages doesn't flood the service the command calls.
const PARALLEL: usize = 4;
/// Bound each translation response and each command stream, including diagnostics.
const TRANSLATION_OUTPUT_LIMIT: u64 = 1024 * 1024;

/// Marks a position in the original page or in the response for one chunk.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Origin {
    Source(usize),
    Translation { source: usize, offset: usize },
}

pub(crate) struct PageText {
    pub markdown: Rc<str>,
    /// Byte positions in the displayed Markdown and their stable origins.
    parts: Vec<(usize, Origin)>,
}

impl PageText {
    pub fn source(markdown: Rc<str>) -> Self {
        Self {
            markdown,
            parts: Vec::new(),
        }
    }

    pub fn origin(&self, byte: usize) -> Origin {
        let after = self.parts.partition_point(|&(start, _)| start <= byte);
        let Some(&(start, origin)) = after.checked_sub(1).and_then(|index| self.parts.get(index))
        else {
            return Origin::Source(byte);
        };
        match origin {
            Origin::Source(offset) => Origin::Source(offset + byte - start),
            Origin::Translation { source, offset } => Origin::Translation {
                source,
                offset: offset + byte - start,
            },
        }
    }
}

type PageKey = (usize, u64);

struct Task {
    page: PageKey,
    index: usize,
    text: String,
    list_fragment: bool,
}

#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    workers: usize,
    closed: bool,
}

type Answer = (PageKey, usize, Result<String, TranslateFailed>);

struct Chunk {
    span: Range<usize>,
    list: Option<Range<usize>>,
}

struct Job {
    chunks: Vec<Chunk>,
    translated: Vec<Option<String>>,
    asked: Vec<bool>,
    failed: Option<TranslateFailed>,
}

impl Job {
    fn progress(&self) -> (usize, usize) {
        (
            self.translated.iter().filter(|t| t.is_some()).count(),
            self.chunks.len(),
        )
    }

    fn show(&self, mode: Mode, page: Rc<str>) -> PageText {
        if self.failed.is_some() || self.progress().0 == 0 {
            return PageText::source(page);
        }
        let mut markdown = String::new();
        let mut parts = Vec::new();
        let mut append = |text: &str, origins: &[(usize, Origin)]| {
            if !markdown.is_empty() {
                markdown.push_str("\n\n");
            }
            parts.extend(
                origins
                    .iter()
                    .map(|&(byte, origin)| (markdown.len() + byte, origin)),
            );
            markdown.push_str(text);
        };
        let mut next = 0;
        for group in self
            .chunks
            .chunk_by(|a, b| a.list.is_some() && a.list == b.list)
        {
            let translated = &self.translated[next..next + group.len()];
            next += group.len();
            let span = group[0].list.as_ref().unwrap_or(&group[0].span);
            let source = &page[span.clone()];
            let source_start = [(0, Origin::Source(span.start))];
            let answer = if group.len() == 1 {
                translated[0].as_deref().map(Cow::Borrowed)
            } else if translated.iter().any(Option::is_some) {
                let mut combined = String::new();
                let mut end = span.start;
                for (chunk, reply) in group.iter().zip(translated) {
                    combined.push_str(&page[end..chunk.span.start]);
                    let content = reply.as_deref().unwrap_or(&page[chunk.span.clone()]);
                    combined.push_str(content.trim_matches(['\r', '\n']));
                    end = chunk.span.end;
                }
                combined.push_str(&page[end..span.end]);
                Some(Cow::Owned(combined))
            } else {
                None
            };
            let Some(answer) = answer
                .as_deref()
                .filter(|text| text.trim() != source.trim())
            else {
                append(source, &source_start);
                continue;
            };
            let original = blocks(source);
            let translation = blocks(answer);
            let paired = original.len() == translation.len();
            let source_at = |block| span.start + slice_offset(source, block);
            let translated_at = |block, source| Origin::Translation {
                source,
                offset: slice_offset(answer, block),
            };
            if mode == Mode::Both && paired {
                for (a, b) in original.into_iter().zip(translation) {
                    append(a, &[(0, Origin::Source(source_at(a)))]);
                    if a.trim() != b.trim() {
                        // Blank lines alone join consecutive Markdown lists.
                        if contains_list(a) && contains_list(b) {
                            append("---", &[]);
                        }
                        let source = source_at(a);
                        let mut origins = vec![(0, translated_at(b, source))];
                        paired_items(a, b, source, slice_offset(answer, b), 0, &mut origins);
                        append(b, &origins);
                    }
                }
                continue;
            }
            if mode == Mode::Both {
                append(source, &source_start);
                append(
                    "---",
                    &[(
                        0,
                        Origin::Translation {
                            source: span.start,
                            offset: answer.len(),
                        },
                    )],
                );
                append(
                    answer,
                    &[(
                        0,
                        Origin::Translation {
                            source: span.start,
                            offset: 0,
                        },
                    )],
                );
                continue;
            }
            // Keep the response's Markdown intact. Equal blocks keep their
            // source positions even when the response inserts or drops a block.
            let origins: Vec<_> = if paired {
                let mut origins = Vec::new();
                for (a, b) in original.into_iter().zip(translation) {
                    let byte = slice_offset(answer, b);
                    let source = source_at(a);
                    if a == b {
                        origins.push((byte, Origin::Source(source)));
                    } else {
                        origins.push((byte, translated_at(b, source)));
                        paired_items(a, b, source, byte, byte, &mut origins);
                    }
                }
                origins
            } else {
                use similar::{Algorithm, DiffTag, capture_diff_slices};
                let mut matched = vec![None; translation.len()];
                for op in capture_diff_slices(Algorithm::Myers, &original, &translation) {
                    if op.tag() == DiffTag::Equal {
                        for (old, new) in op.old_range().zip(op.new_range()) {
                            matched[new] = Some(source_at(original[old]));
                        }
                    }
                }
                translation
                    .into_iter()
                    .zip(matched)
                    .map(|(b, source)| {
                        let origin =
                            source.map_or_else(|| translated_at(b, span.start), Origin::Source);
                        (slice_offset(answer, b), origin)
                    })
                    .collect()
            };
            append(answer, &origins);
        }
        PageText {
            markdown: markdown.into(),
            parts,
        }
    }
}

/// Runs up to four translation workers across the open document.
pub struct Translator {
    engine: Engine,
    queue: Arc<Mutex<Queue>>,
    tx: Sender<Answer>,
    answers: Receiver<Answer>,
    jobs: RefCell<HashMap<PageKey, Job>>,
}

impl Drop for Translator {
    fn drop(&mut self) {
        let mut queue = self.queue.lock().expect("translation queue");
        queue.closed = true;
        queue.tasks.clear();
    }
}

impl Translator {
    pub fn new(engine: Engine) -> Translator {
        let (tx, answers) = mpsc::channel();
        Translator {
            engine,
            queue: Arc::default(),
            tx,
            answers,
            jobs: RefCell::default(),
        }
    }

    pub fn destination(&self) -> String {
        self.engine.destination()
    }

    /// Laying out a page never starts a request.
    pub fn display(&self, mode: Mode, number: usize, page: Rc<str>) -> PageText {
        if mode != Mode::Original
            && let Some(job) = self.jobs.borrow().get(&key(number, &page))
        {
            return job.show(mode, page);
        }
        PageText::source(page)
    }

    pub fn request(&self, number: usize, page: &str) -> (usize, usize) {
        let key = key(number, page);
        let mut jobs = self.jobs.borrow_mut();
        let job = jobs.entry(key).or_insert_with(|| {
            let chunks = chunks(page);
            Job {
                translated: vec![None; chunks.len()],
                asked: vec![false; chunks.len()],
                chunks,
                failed: None,
            }
        });
        if job.failed.is_none() {
            for (index, chunk) in job.chunks.iter().enumerate() {
                if job.translated[index].is_none() && !job.asked[index] {
                    job.asked[index] = true;
                    self.ask(Task {
                        page: key,
                        index,
                        text: page[chunk.span.clone()].to_owned(),
                        list_fragment: chunk.list.is_some(),
                    });
                }
            }
        }
        job.progress()
    }

    pub fn has_failure(&self, number: usize, page: &str) -> bool {
        self.jobs
            .borrow()
            .get(&key(number, page))
            .is_some_and(|job| job.failed.is_some())
    }

    pub fn failure_message(&self, number: usize, page: &str) -> Option<String> {
        let jobs = self.jobs.borrow();
        Some(jobs.get(&key(number, page))?.failed.as_ref()?.to_string())
    }

    pub fn take_failure(&self, number: usize, page: &str) -> Option<TranslateFailed> {
        self.jobs
            .borrow_mut()
            .get_mut(&key(number, page))?
            .failed
            .take()
    }

    fn ask(&self, task: Task) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        queue.tasks.push_back(task);
        if queue.workers < PARALLEL {
            queue.workers += 1;
            let (queue, tx, engine) = (self.queue.clone(), self.tx.clone(), self.engine.clone());
            std::thread::spawn(move || work(&queue, &tx, &engine));
        }
    }

    /// Drops waiting chunks. Those already running finish and are kept.
    pub fn cancel(&self) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        let mut jobs = self.jobs.borrow_mut();
        for task in queue.tasks.drain(..) {
            if let Some(job) = jobs.get_mut(&task.page) {
                job.asked[task.index] = false;
            }
        }
    }

    pub fn busy(&self) -> bool {
        self.jobs
            .borrow()
            .values()
            .any(|job| job.asked.iter().any(|asked| *asked))
    }

    /// Collects answers and returns the pages whose layouts may have changed.
    pub fn receive(&self) -> HashSet<usize> {
        let mut changed = HashSet::new();
        let mut jobs = self.jobs.borrow_mut();
        while let Ok((page, index, answer)) = self.answers.try_recv() {
            let Some(job) = jobs.get_mut(&page) else {
                continue;
            };
            job.asked[index] = false;
            match answer {
                Ok(text) if !text.trim().is_empty() => job.translated[index] = Some(text),
                Ok(_) => job.failed = Some(TranslateFailed::Empty),
                Err(error) => job.failed = Some(error),
            }
            changed.insert(page.0);
        }
        changed
    }
}

/// Drops the worker count under the same lock that finds the queue empty.
fn work(queue: &Mutex<Queue>, tx: &Sender<Answer>, engine: &Engine) {
    loop {
        let task = {
            let Ok(mut queue) = queue.lock() else {
                return;
            };
            let task = if queue.closed {
                None
            } else {
                queue.tasks.pop_front()
            };
            let Some(task) = task else {
                queue.workers -= 1;
                return;
            };
            task
        };
        let answer = engine.translate(&task.text).and_then(|answer| {
            if task.list_fragment && !answer.trim().is_empty() {
                return normalize_list_fragment(&task.text, answer);
            }
            Ok(answer)
        });
        if tx.send((task.page, task.index, answer)).is_err() {
            if let Ok(mut queue) = queue.lock() {
                queue.workers -= 1;
            }
            return;
        }
    }
}

fn key(number: usize, page: &str) -> PageKey {
    let mut hasher = DefaultHasher::new();
    page.hash(&mut hasher);
    (number, hasher.finish())
}

fn slice_offset(parent: &str, slice: &str) -> usize {
    slice.as_ptr() as usize - parent.as_ptr() as usize
}

/// Top-level lists that need more than one request, with their item starts.
fn oversized_lists(markdown: &str) -> Vec<(Range<usize>, Vec<usize>)> {
    use pulldown_cmark::{Event, Parser, Tag};
    let mut lists = Vec::new();
    let mut list: Option<(Range<usize>, Vec<usize>)> = None;
    let mut depth = 0;
    for (event, span) in Parser::new_ext(markdown, crate::render::MARKDOWN).into_offset_iter() {
        match event {
            Event::Start(tag) => {
                if depth == 0 && matches!(tag, Tag::List(_)) && span.len() > CHUNK_CHARS {
                    list = Some((span, Vec::new()));
                } else if depth == 1
                    && matches!(tag, Tag::Item)
                    && let Some((_, items)) = &mut list
                {
                    let start = markdown[..span.start].rfind('\n').map_or(0, |at| at + 1);
                    items.push(start);
                }
                depth += 1;
            }
            Event::End(_) => {
                depth -= 1;
                if depth == 0
                    && let Some(list) = list.take()
                {
                    lists.push(list);
                }
            }
            _ => {}
        }
    }
    lists
}

/// Independent replies must rejoin the same list. Different list markers
/// split a CommonMark list, even when all corresponding items are present.
fn normalize_list_fragment(source: &str, mut answer: String) -> Result<String, TranslateFailed> {
    let (marker, original, _) = list_fragment(source).ok_or(TranslateFailed::ListStructure)?;
    let (_, translated, markers) = list_fragment(&answer).ok_or(TranslateFailed::ListStructure)?;
    if original != translated {
        return Err(TranslateFailed::ListStructure);
    }
    for at in markers {
        answer.replace_range(at..at + 1, marker);
    }
    Ok(answer)
}

fn list_fragment(markdown: &str) -> Option<(&str, Vec<(usize, bool)>, Vec<usize>)> {
    use pulldown_cmark::{Event, Parser, Tag};
    let mut lists = Vec::new();
    let mut items = Vec::new();
    let mut markers = Vec::new();
    for (event, span) in Parser::new_ext(markdown, crate::render::MARKDOWN).into_offset_iter() {
        if lists.is_empty() && (!markers.is_empty() || !matches!(event, Event::Start(Tag::List(_))))
        {
            return None;
        }
        match event {
            Event::Start(Tag::List(start)) => lists.push(start.is_some()),
            Event::End(pulldown_cmark::TagEnd::List(_)) => {
                lists.pop();
            }
            Event::Start(Tag::Item) => {
                let ordered = *lists.last()?;
                items.push((lists.len(), ordered));
                if lists.len() == 1 {
                    // Parser positions begin at the item's marker. Skip the digits
                    // in an ordered list, leaving the single delimiter byte.
                    let token = markdown[span.start..].trim_start_matches([' ', '\t']);
                    let start = slice_offset(markdown, token);
                    let delimiter = token.bytes().take_while(u8::is_ascii_digit).count();
                    markers.push(start + delimiter);
                }
            }
            _ => {}
        }
    }
    let at = *markers.first()?;
    Some((markdown.get(at..at + 1)?, items, markers))
}

fn paired_items(
    source: &str,
    answer: &str,
    source_start: usize,
    answer_start: usize,
    display_start: usize,
    origins: &mut Vec<(usize, Origin)>,
) {
    use pulldown_cmark::{Event, Parser, Tag};
    let items = |markdown: &str| {
        let mut depth = 0;
        Parser::new_ext(markdown, crate::render::MARKDOWN)
            .into_offset_iter()
            .filter_map(|(event, span)| match event {
                Event::Start(tag) => {
                    depth += 1;
                    matches!(tag, Tag::Item).then_some((span.start, depth))
                }
                Event::End(_) => {
                    depth -= 1;
                    None
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (a, b) = (items(source), items(answer));
    if a.iter()
        .map(|&(_, depth)| depth)
        .eq(b.iter().map(|&(_, depth)| depth))
    {
        origins.extend(a.into_iter().zip(b).map(|((source, _), (answer, _))| {
            (
                display_start + answer,
                Origin::Translation {
                    source: source_start + source,
                    offset: answer_start + answer,
                },
            )
        }));
    }
}

/// Request boundaries leave nested lists, code blocks and individual items intact.
fn chunks(page: &str) -> Vec<Chunk> {
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut push = |span: Range<usize>, list: Option<Range<usize>>| match chunks.last_mut() {
        Some(last) if last.list == list && span.end - last.span.start < CHUNK_CHARS => {
            last.span.end = span.end;
        }
        _ => chunks.push(Chunk { span, list }),
    };
    let mut end = 0;
    for (list, items) in oversized_lists(page) {
        for block in blocks(&page[end..list.start]) {
            let start = slice_offset(page, block);
            push(start..start + block.len(), None);
        }
        let starts =
            std::iter::once(list.start).chain(items.into_iter().filter(|&item| item > list.start));
        let mut starts = starts.chain(std::iter::once(list.end)).peekable();
        while let Some(start) = starts.next() {
            if let Some(&next) = starts.peek() {
                let end = start + page[start..next].trim_end().len();
                push(start..end, Some(list.clone()));
            }
        }
        end = list.end;
    }
    for block in blocks(&page[end..]) {
        let start = slice_offset(page, block);
        push(start..start + block.len(), None);
    }
    chunks
}

/// Sends `input` to `command` on stdin and returns what it prints.
fn run(command: &[String], input: &str) -> Result<String, TranslateFailed> {
    run_with_deadline(command, input, CHUNK_TIMEOUT)
}

fn run_with_deadline(
    command: &[String],
    input: &str,
    deadline: Duration,
) -> Result<String, TranslateFailed> {
    let program = command[0].clone();
    let start_error = |source| TranslateFailed::Start {
        program: program.clone(),
        source,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(start_error)?;
    runtime.block_on(async {
        let mut process = tokio::process::Command::new(&program);
        process
            .args(&command[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        process.process_group(0);
        let mut child = process.spawn().map_err(start_error)?;
        #[cfg(unix)]
        let group = child.id();
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let output = async {
            let write = async {
                let result = stdin.write_all(input.as_bytes()).await;
                drop(stdin);
                // Keep the exit diagnostic if the command failed too.
                Ok(result)
            };
            let (input_result, out, err) = futures_util::future::try_join3(
                write,
                command_output(stdout, &program, "stdout"),
                command_output(stderr, &program, "stderr"),
            )
            .await?;
            // Keep the leader unreaped until the pipes close. Its descendants
            // can inherit them, even if the command itself has already exited.
            let status = child.wait().await.map_err(start_error)?;
            Ok::<_, TranslateFailed>((status, input_result, out, err))
        };
        let (status, input_result, stdout, stderr) =
            match tokio::time::timeout(deadline, output).await {
                Ok(Ok(output)) => output,
                failure => {
                    #[cfg(unix)]
                    if let Some(group) = group {
                        // The child started a process group whose leader is this PID.
                        unsafe { libc::kill(-(group as libc::pid_t), libc::SIGKILL) };
                    }
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(match failure {
                        Ok(Err(error)) => error,
                        _ => TranslateFailed::Timeout {
                            program: program.clone(),
                        },
                    });
                }
            };
        if !status.success() {
            return Err(TranslateFailed::Exit {
                program: program.clone(),
                status,
                stderr: String::from_utf8_lossy(&stderr).trim().to_owned(),
            });
        }
        input_result.map_err(|source| TranslateFailed::Input {
            program: program.clone(),
            source,
        })?;
        String::from_utf8(stdout).map_err(|_| TranslateFailed::NotText {
            program: program.clone(),
        })
    })
}

async fn command_output(
    pipe: impl tokio::io::AsyncRead + Unpin,
    program: &str,
    stream: &'static str,
) -> Result<Vec<u8>, TranslateFailed> {
    let mut output = Vec::new();
    let read = pipe
        .take(TRANSLATION_OUTPUT_LIMIT + 1)
        .read_to_end(&mut output)
        .await
        .map_err(|source| TranslateFailed::Output {
            program: program.to_owned(),
            stream,
            source,
        })?;
    if read as u64 > TRANSLATION_OUTPUT_LIMIT {
        return Err(TranslateFailed::OutputLimit {
            program: program.to_owned(),
            stream,
            limit: TRANSLATION_OUTPUT_LIMIT,
        });
    }
    Ok(output)
}

fn contains_list(markdown: &str) -> bool {
    pulldown_cmark::Parser::new_ext(markdown, crate::render::MARKDOWN).any(|event| {
        matches!(
            event,
            pulldown_cmark::Event::Start(pulldown_cmark::Tag::List(_))
        )
    })
}

/// Ranges whose internal blank lines belong to the same Markdown block.
fn unsplittable_blocks(markdown: &str) -> Vec<Range<usize>> {
    use pulldown_cmark::{Event, Parser, Tag};
    let mut ranges: Vec<Range<usize>> = Vec::new();
    for (event, span) in Parser::new_ext(markdown, crate::render::MARKDOWN).into_offset_iter() {
        if matches!(event, Event::Start(Tag::List(_) | Tag::CodeBlock(_)))
            && ranges.last().is_none_or(|range| span.start >= range.end)
        {
            ranges.push(span);
        }
    }
    ranges
}

/// Markdown cut at blank lines, keeping a fenced block whole even when it
/// holds blank lines.
fn blocks(markdown: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut start: Option<usize> = None;
    let mut fence: Option<(char, usize)> = None;
    let mut at = 0;
    let mut grouped = unsplittable_blocks(markdown).into_iter().peekable();
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim();
        while grouped.peek().is_some_and(|span| span.end <= at) {
            grouped.next();
        }
        let inside_group = grouped
            .peek()
            .is_some_and(|span| span.start < at + line.len());
        if inside_group {
            if !trimmed.is_empty() {
                start.get_or_insert(at);
            }
        } else if let Some((marker, opening_len)) = fence {
            let closing_len = trimmed.chars().take_while(|c| *c == marker).count();
            if closing_len >= opening_len && trimmed[closing_len..].trim().is_empty() {
                fence = None;
            }
        } else if trimmed.is_empty() {
            if let Some(from) = start.take() {
                blocks.push(markdown[from..at].trim_end());
            }
        } else {
            start.get_or_insert(at);
            if let Some(marker @ ('`' | '~' | '$')) = trimmed.chars().next() {
                let length = trimmed.chars().take_while(|c| *c == marker).count();
                let opening = if marker == '$' {
                    length == 2 && !(trimmed.len() > 2 && trimmed.ends_with("$$"))
                } else {
                    length >= 3 && (marker != '`' || !trimmed[length..].contains('`'))
                };
                if opening {
                    fence = Some((marker, length));
                }
            }
        }
        at += line.len();
    }
    if let Some(from) = start {
        blocks.push(markdown[from..].trim_end());
    }
    blocks
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::Command;

    enum Shown {
        Ready(Rc<str>),
        Partial {
            text: Rc<str>,
            done: usize,
            total: usize,
        },
        Failed(TranslateFailed),
    }

    impl Translator {
        fn show(&self, mode: Mode, page: Rc<str>) -> Shown {
            if mode == Mode::Original {
                return Shown::Ready(page);
            }
            if let Some(error) = self.take_failure(0, &page) {
                return Shown::Failed(error);
            }
            let (done, total) = self.request(0, &page);
            let text = self.display(mode, 0, page).markdown;
            if done == total {
                Shown::Ready(text)
            } else {
                Shown::Partial { text, done, total }
            }
        }
    }

    fn sh(script: &str) -> Engine {
        Engine::Command(vec!["sh".into(), "-c".into(), script.into()])
    }

    /// Waits for the page's translation the way the reader does.
    fn settle(translator: &Translator, mode: Mode, page: &str) -> Shown {
        loop {
            match translator.show(mode, page.into()) {
                Shown::Partial { .. } => {
                    while translator.receive().is_empty() {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                }
                shown => return shown,
            }
        }
    }

    fn text(shown: Shown) -> String {
        match shown {
            Shown::Ready(text) => text.to_string(),
            Shown::Partial { done, total, .. } => panic!("{done} of {total} chunks"),
            Shown::Failed(error) => panic!("{error}"),
        }
    }

    #[test]
    fn the_command_gets_the_page_on_stdin_and_its_output_is_the_translation() {
        let translator = Translator::new(sh("tr a-z A-Z"));
        let shown = text(settle(&translator, Mode::Translated, "hello\n"));
        assert_eq!(shown, "HELLO");
    }

    #[test]
    fn a_slow_command_leaves_the_original_waiting_instead_of_blocking() {
        let translator = Translator::new(sh("sleep 2; cat"));
        let asked = std::time::Instant::now();
        assert!(matches!(
            translator.show(Mode::Translated, "page".into()),
            Shown::Partial {
                done: 0,
                total: 1,
                ..
            }
        ));
        assert!(asked.elapsed() < std::time::Duration::from_millis(500));
        assert!(translator.busy());
        assert!(translator.receive().is_empty());
    }

    #[test]
    fn both_pairs_the_page_with_its_translation_once_it_arrives() {
        let translator = Translator::new(sh("tr a-z A-Z"));
        let shown = text(settle(&translator, Mode::Both, "one\n\ntwo"));
        assert_eq!(shown, "one\n\nONE\n\ntwo\n\nTWO");
    }

    fn both(original: &str, answer: &str) -> Rc<str> {
        let job = Job {
            chunks: vec![Chunk {
                span: 0..original.len(),
                list: None,
            }],
            translated: vec![Some(answer.into())],
            asked: vec![false],
            failed: None,
        };
        job.show(Mode::Both, original.into()).markdown
    }

    #[test]
    fn both_shows_each_block_under_its_translation_and_code_once() {
        let shown = both(
            "one\n\n```\nx\n\ny\n```\n\ntwo",
            "uno\n\n```\nx\n\ny\n```\n\ndos",
        );
        assert_eq!(&*shown, "one\n\nuno\n\n```\nx\n\ny\n```\n\ntwo\n\ndos");
    }

    #[test]
    fn blocks_that_dont_pair_up_show_the_whole_translation_after_the_original() {
        let shown = both("one\n\ntwo", "uno dos");
        assert_eq!(&*shown, "one\n\ntwo\n\n---\n\nuno dos");
    }

    #[test]
    fn a_page_is_translated_once_while_the_document_is_open() {
        let dir = std::env::temp_dir().join(format!("leaf-translate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let count = dir.join("count");
        let script = format!("echo x >> '{}'; cat", count.display());
        let translator = Translator::new(sh(&script));
        text(settle(&translator, Mode::Translated, "page"));
        text(settle(&translator, Mode::Both, "page"));
        assert_eq!(std::fs::read_to_string(&count).unwrap().lines().count(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failing_command_says_what_it_printed() {
        let translator = Translator::new(sh("echo no key >&2; exit 3"));
        let Shown::Failed(error) = settle(&translator, Mode::Translated, "page") else {
            panic!("the command failed, so the translation should have");
        };
        assert!(error.to_string().contains("no key"), "{error}");
        assert!(matches!(
            translator.show(Mode::Translated, "page".into()),
            Shown::Partial { done: 0, .. }
        ));
    }

    /// Pages whose blocks are long enough that each is a chunk of its own.
    fn page_of(words: &[&str]) -> String {
        let blocks: Vec<String> = words
            .iter()
            .map(|w| {
                format!("{w} ")
                    .repeat(CHUNK_CHARS / (w.len() + 1))
                    .trim_end()
                    .to_owned()
            })
            .collect();
        blocks.join("\n\n")
    }

    fn wait_idle(translator: &Translator) {
        while translator.busy() {
            translator.receive();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn no_more_than_parallel_commands_run_at_once_across_pages() {
        let dir = std::env::temp_dir().join(format!("leaf-parallel-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("running")).unwrap();
        let script = format!(
            "cd '{}'; touch running/$$; ls running | wc -l >> counts; sleep 0.2; rm running/$$; cat",
            dir.display()
        );
        let translator = Translator::new(sh(&script));
        for page in ["a", "b", "c"] {
            let page = page_of(&[page, page, page]);
            translator.show(Mode::Translated, page.as_str().into());
        }
        wait_idle(&translator);
        let counts = std::fs::read_to_string(dir.join("counts")).unwrap();
        let most = counts
            .lines()
            .filter_map(|l| l.trim().parse::<usize>().ok())
            .max();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(counts.lines().count(), 9);
        assert!(most.unwrap() <= PARALLEL, "{counts}");
    }

    #[test]
    fn cancel_drops_waiting_chunks_and_asking_again_sends_only_those() {
        let translator = Translator::new(sh("sleep 0.2; tr a-z A-Z"));
        let words: Vec<String> = (0..8).map(|i| format!("w{i}")).collect();
        let page = page_of(&words.iter().map(String::as_str).collect::<Vec<_>>());
        translator.show(Mode::Translated, page.as_str().into());
        translator.cancel();
        wait_idle(&translator);
        let Shown::Partial { done, total: 8, .. } =
            translator.show(Mode::Translated, page.as_str().into())
        else {
            panic!("only the chunks already running should have come back");
        };
        assert!(done <= PARALLEL, "{done}");
        wait_idle(&translator);
        assert!(matches!(
            translator.show(Mode::Translated, page.as_str().into()),
            Shown::Ready(_)
        ));
    }

    #[test]
    fn a_failed_chunk_keeps_the_others_and_is_tried_again_when_asked() {
        let dir = std::env::temp_dir().join(format!("leaf-retry-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = format!(
            r#"input=$(cat); case "$input" in *bad*) [ -e '{0}/once' ] || {{ touch '{0}/once'; echo down >&2; exit 1; }};; esac; printf %s "$input" | tr a-z A-Z"#,
            dir.display()
        );
        let translator = Translator::new(sh(&script));
        let page = page_of(&["good", "bad"]);
        translator.show(Mode::Translated, page.as_str().into());
        wait_idle(&translator);
        assert!(matches!(
            translator.show(Mode::Translated, page.as_str().into()),
            Shown::Failed(_)
        ));
        let Shown::Partial {
            text: partial,
            done: 1,
            total: 2,
        } = translator.show(Mode::Translated, page.as_str().into())
        else {
            panic!("the good chunk should be kept and the bad one asked again");
        };
        assert!(partial.starts_with("GOOD"), "{partial}");
        wait_idle(&translator);
        let shown = text(translator.show(Mode::Translated, page.as_str().into()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(shown.contains("BAD"), "{shown}");
    }

    #[test]
    fn a_long_page_is_cut_into_chunks_of_whole_blocks() {
        let block = "word ".repeat(100).trim_end().to_owned();
        let page = [block.as_str(); 5].join("\n\n");
        let chunks = chunks(&page);
        assert_eq!(chunks.len(), 3);
        assert!(chunks.iter().all(|c| c.span.len() < CHUNK_CHARS));
        assert_eq!(
            chunks
                .into_iter()
                .map(|chunk| &page[chunk.span])
                .collect::<Vec<_>>()
                .join("\n\n"),
            page
        );
    }

    #[test]
    fn chunks_that_came_back_show_translated_while_the_rest_wait_in_the_original() {
        let script = r#"input=$(cat); case "$input" in *slow*) sleep 2;; esac; printf %s "$input" | tr a-z A-Z"#;
        let translator = Translator::new(sh(script));
        let fast = "fast ".repeat(300).trim_end().to_owned();
        let page = format!("{fast}\n\nslow");
        assert!(matches!(
            translator.show(Mode::Translated, page.as_str().into()),
            Shown::Partial {
                done: 0,
                total: 2,
                ..
            }
        ));
        while translator.receive().is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let Shown::Partial {
            text,
            done: 1,
            total: 2,
        } = translator.show(Mode::Translated, page.as_str().into())
        else {
            panic!("the fast chunk should be back and the slow one not");
        };
        assert!(text.starts_with("FAST"), "{text}");
        assert!(text.ends_with("\n\nslow"), "{text}");
    }

    #[test]
    fn original_never_runs_the_command() {
        let translator = Translator::new(sh("exit 1"));
        assert_eq!(text(translator.show(Mode::Original, "page".into())), "page");
        assert!(!translator.busy());
    }

    fn api(url: &str) -> Api {
        Api {
            to: "Traditional Chinese".into(),
            model: "gpt-4o-mini".into(),
            url: url.into(),
            key: Some(Key::Env("OPENAI_API_KEY".into())),
        }
    }

    #[test]
    fn an_api_setting_needs_a_language_a_model_a_web_address_and_a_variable_name() {
        assert!(api(DEFAULT_URL).check().is_ok());
        assert!(api("http://localhost:11434/v1").check().is_ok());
        assert!(api("localhost:11434").check().is_err());
        assert!(api("ftp://example.com").check().is_err());
        let mut blank = api(DEFAULT_URL);
        blank.model = " ".into();
        assert!(blank.check().is_err());
        let mut named = api(DEFAULT_URL);
        named.key = Some(Key::Env("A=B".into()));
        assert!(named.check().is_err());
        named.key = None;
        assert!(named.check().is_ok());
    }

    fn settings(text: &str) -> Settings {
        toml::from_str(text).unwrap()
    }

    #[test]
    fn a_command_takes_the_shared_language_as_to() {
        let set = settings("command = [\"trans\", \"-b\", \":{to}\"]\nto = \"zh-TW\"");
        assert_eq!(
            set.engine(),
            Ok(Engine::Command(vec![
                "trans".into(),
                "-b".into(),
                ":zh-TW".into()
            ]))
        );
        let missing = settings("command = [\"trans\", \":{to}\"]");
        assert!(missing.engine().unwrap_err().contains("translate.to"));
        assert!(settings("command = [\"\"]").engine().is_err());
        assert!(settings("").engine().is_err());
    }

    #[test]
    fn the_openai_compatible_engine_needs_a_language_and_a_model() {
        let set = settings(
            "engine = \"openai-compatible\"\nto = \"Japanese\"\nmodel = \"m\"\nurl = \"http://localhost:11434/v1\"",
        );
        let Ok(Engine::Api(api)) = set.engine() else {
            panic!("these settings make an API engine");
        };
        assert_eq!(
            (api.to.as_str(), api.model.as_str(), api.key),
            ("Japanese", "m", None)
        );
        let error = settings("engine = \"openai-compatible\"\nto = \"Japanese\"")
            .engine()
            .unwrap_err();
        assert!(error.contains("translate.model"), "{error}");
        assert!(toml::from_str::<Settings>("engine = \"google\"").is_err());
    }

    #[test]
    fn both_forms_of_the_printed_example_pass_the_settings_check() {
        let engine = |text: &str| {
            let config: crate::config::Config = toml::from_str(text).unwrap();
            config.translate_engine().unwrap().unwrap()
        };
        assert!(matches!(engine(EXAMPLE), Engine::Api(_)));
        let command = EXAMPLE.split_once("# Or a command").unwrap().1;
        let command: String = command
            .lines()
            .skip(1)
            .filter_map(|line| line.strip_prefix("# "))
            .map(|line| format!("{line}\n"))
            .collect();
        assert!(matches!(engine(&command), Engine::Command(_)));
    }

    #[test]
    fn a_key_is_written_out_or_names_a_variable_and_never_both() {
        let parsed = |lines: &str| {
            let settings: Settings = toml::from_str(&format!(
                "engine = \"openai-compatible\"\nto = \"French\"\nmodel = \"m\"\n{lines}"
            ))
            .unwrap();
            settings.engine().map(|engine| match engine {
                Engine::Api(api) => api.key,
                Engine::Command(_) => unreachable!(),
            })
        };
        let literal = parsed(r#"key = "FAKE-KEY""#).unwrap();
        assert_eq!(literal, Some(Key::Literal(Secret("FAKE-KEY".into()))));
        assert!(!format!("{literal:?}").contains("FAKE-KEY"));
        assert_eq!(
            parsed(r#"key = "$NAME""#),
            Ok(Some(Key::Env("NAME".into())))
        );
        assert_eq!(
            parsed(r#"key_env = "NAME""#),
            Ok(Some(Key::Env("NAME".into())))
        );
        assert_eq!(parsed(""), Ok(None));
        for bad in [
            r#"key = """#,
            r#"key = "$""#,
            r#"key = "${NAME}""#,
            r#"key = "FAKE KEY""#,
            "key = \"FAKE-KEY\"\nkey_env = \"NAME\"",
        ] {
            let why = parsed(bad).unwrap_err();
            assert!(!why.contains("FAKE"), "{why}");
        }
    }

    #[test]
    fn a_key_variable_that_holds_nothing_is_named() {
        let engine = Engine::Api(Api {
            key: Some(Key::Env("SOME_KEY".into())),
            ..api("https://example.com/v1")
        });
        assert_eq!(engine.missing_key(|_| None), Some("SOME_KEY"));
        assert_eq!(engine.missing_key(|_| Some(" ".into())), Some("SOME_KEY"));
        assert_eq!(engine.missing_key(|_| Some("secret".into())), None);
        assert_eq!(sh("cat").missing_key(|_| None), None);
    }

    #[test]
    fn the_destination_is_the_program_or_the_api_host() {
        assert_eq!(
            Engine::Api(api("https://api.openai.com/v1")).destination(),
            "https://api.openai.com"
        );
        assert_eq!(sh("cat").destination(), "sh");
    }

    #[test]
    fn the_api_gets_the_page_with_the_key_and_its_reply_is_the_translation() {
        for setting in [
            r#"key = "secret""#,
            r#"key = "$LEAF_TEST_TRANSLATE_KEY""#,
            r#"key_env = "LEAF_TEST_TRANSLATE_KEY""#,
        ] {
            sends_the_key(setting);
        }
    }

    fn sends_the_key(setting: &str) {
        use std::io::{BufRead, BufReader, Read};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let seen = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut head, mut length) = (String::new(), 0);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                head.push_str(&line);
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let reply = r#"{"choices":[{"message":{"content":"你好"}}]}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            (head, String::from_utf8(body).unwrap())
        });
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "translate::tests::authenticated_request_child"])
            .env(
                "LEAF_TEST_TRANSLATE_URL",
                format!("http://127.0.0.1:{port}/v1/?tenant=blue"),
            )
            .env("LEAF_TEST_TRANSLATE_KEY", "secret")
            .env("LEAF_TEST_TRANSLATE_SETTING", setting)
            .output()
            .unwrap();
        let report = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && report.contains("1 passed"),
            "{report}"
        );
        let (head, body) = seen.join().unwrap();
        assert!(
            head.starts_with("POST /v1/chat/completions?tenant=blue "),
            "{head}"
        );
        assert!(
            head.to_ascii_lowercase()
                .contains("authorization: bearer secret"),
            "{head}"
        );
        let body: serde_json::Value = serde_json::from_str(&body).unwrap();
        assert_eq!(body["model"], "gpt-4o-mini");
        assert_eq!(body["messages"][1]["content"], "hello");
    }

    #[test]
    fn authenticated_request_child() {
        let Ok(url) = std::env::var("LEAF_TEST_TRANSLATE_URL") else {
            return;
        };
        let setting = std::env::var("LEAF_TEST_TRANSLATE_SETTING").unwrap();
        let settings: Settings = toml::from_str(&format!(
            "engine = \"openai-compatible\"\nto = \"Traditional Chinese\"\nmodel = \"gpt-4o-mini\"\nurl = \"{url}\"\n{setting}"
        ))
        .unwrap();
        assert_eq!(
            settings.engine().unwrap().translate("hello").unwrap(),
            "你好"
        );
    }

    #[test]
    fn large_lists_are_requested_by_whole_items_and_reassembled() {
        let list = (7..30)
            .map(|i| format!("{i}. {}", "word ".repeat(80)))
            .collect::<Vec<_>>()
            .join("\n\n");
        let planned = chunks(&list);
        assert!(planned.len() > 1);
        assert!(planned.iter().all(|chunk| chunk.span.len() <= CHUNK_CHARS));
        let translator = Translator::new(sh("sed 's/word/translated/g; s/\\./)/'"));
        let result = text(settle(&translator, Mode::Translated, &list));
        for i in 7..30 {
            assert!(result.contains(&format!("{i}. translated")));
        }
        let both = text(settle(&translator, Mode::Both, &list));
        assert_eq!(both.matches("\n\n---\n\n").count(), 1);
        assert!(both.contains("29. word") && both.contains("29. translated"));
    }

    #[test]
    fn a_reply_that_drops_a_list_item_is_retryable() {
        assert!(matches!(
            normalize_list_fragment("1. First\n2. Second", "1. Only one".into()),
            Err(TranslateFailed::ListStructure),
        ));
    }

    #[test]
    fn changing_a_command_or_api_destination_changes_the_notice_key() {
        assert_ne!(sh("one").notice_key(), sh("two").notice_key());
        assert_ne!(
            Engine::Api(api("https://example.com/v1")).notice_key(),
            Engine::Api(api("https://example.com/other")).notice_key()
        );
    }

    #[test]
    fn the_api_does_not_follow_redirects() {
        use std::io::{BufRead, BufReader};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let destination = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let redirect = destination.local_addr().unwrap();
        let serving = std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
            }
            write!(stream, "HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{redirect}/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let mut api = api(&format!("http://127.0.0.1:{port}/v1"));
        api.key = None;
        assert!(matches!(
            api.ask("private text"),
            Err(TranslateFailed::Api { status: 307, .. })
        ));
        serving.join().unwrap();
        assert_eq!(
            destination.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    }

    #[test]
    fn incomplete_api_replies_keep_the_chunk_retryable() {
        for reason in ["length", "content_filter"] {
            let reply = serde_json::json!({"choices": [
                {"finish_reason": reason, "message": {"content": "partial"}}
            ]});
            assert!(matches!(
                completion("example", &reply.to_string()),
                Err(TranslateFailed::Incomplete { .. })
            ));
        }
        for reason in [serde_json::Value::Null, "stop".into()] {
            let reply = serde_json::json!({"choices": [
                {"finish_reason": reason, "message": {"content": "complete"}}
            ]});
            assert_eq!(
                completion("example", &reply.to_string()).unwrap(),
                "complete"
            );
        }
    }

    #[test]
    fn an_early_stdin_close_rejects_success_but_preserves_exit_errors() {
        let input = "x".repeat(512 * 1024);
        let Engine::Command(command) = sh("exec 0<&-; printf partial") else {
            unreachable!()
        };
        assert!(matches!(
            run(&command, &input),
            Err(TranslateFailed::Input { .. })
        ));
        let Engine::Command(command) = sh("exec 0<&-; echo diagnostic >&2; exit 1") else {
            unreachable!()
        };
        assert!(
            matches!(run(&command, &input), Err(TranslateFailed::Exit { stderr, .. }) if stderr == "diagnostic")
        );
    }

    #[test]
    fn both_command_output_streams_have_a_limit() {
        for (stream, redirect) in [("stdout", ""), ("stderr", " >&2")] {
            let script = format!(
                "head -c {} /dev/zero{redirect}",
                TRANSLATION_OUTPUT_LIMIT + 1
            );
            let Engine::Command(command) = sh(&script) else {
                unreachable!()
            };
            assert!(
                matches!(run(&command, ""), Err(TranslateFailed::OutputLimit { stream: actual, .. }) if actual == stream)
            );
        }
    }

    #[test]
    fn translated_code_keeps_its_leading_spaces_and_loose_lists_stay_separate() {
        let source = "    original";
        let translator = Translator::new(sh("sed s/original/translated/"));
        assert_eq!(
            text(settle(&translator, Mode::Translated, source)),
            "    translated"
        );
        let original = "1. First\n\n2. Second";
        let answer = "1. Uno\n\n2. Dos";
        assert_eq!(blocks(original), [original]);
        assert_eq!(
            &*both(original, answer),
            "1. First\n\n2. Second\n\n---\n\n1. Uno\n\n2. Dos"
        );
    }

    #[test]
    fn a_command_with_inherited_pipes_still_times_out() {
        let Engine::Command(command) = sh("sleep 30 &") else {
            unreachable!()
        };
        let started = std::time::Instant::now();
        let error = run_with_deadline(&command, "hello", Duration::from_millis(100)).unwrap_err();
        assert!(matches!(error, TranslateFailed::Timeout { .. }));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn empty_outputs_fail_only_the_page_that_requested_them() {
        let translator = Translator::new(sh(
            r#"input=$(cat); case $input in blank) printf ' \n';; *) printf %s "$input";; esac"#,
        ));
        translator.request(0, "blank");
        translator.request(1, "hello");
        wait_idle(&translator);
        assert!(translator.take_failure(1, "hello").is_none());
        assert!(matches!(
            translator.take_failure(0, "blank"),
            Some(TranslateFailed::Empty)
        ));
        assert_eq!(translator.request(0, "blank"), (0, 1));
        assert_eq!(translator.request(2, ""), (0, 0));
    }

    #[test]
    fn a_short_or_annotated_fence_does_not_close_a_code_block() {
        let page = "````md\n```\n\n````not a close\n\ninside\n````\n\noutside";
        let blocks = blocks(page);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].contains("inside"));
        assert_eq!(blocks[1], "outside");
    }

    #[test]
    fn a_failing_api_says_what_it_answered() {
        let error = refusal(r#"{"error":{"message":"Incorrect API key: FAKE-KEY\/123"}}"#);
        assert!(error.contains("Incorrect API key"), "{error}");
    }

    #[test]
    fn an_answer_without_a_message_does_not_show_an_escaped_key() {
        let error = refusal(r#"{"detail":"bad key FAKE-KEY\/123"}"#);
        assert!(error.contains("bad key ***"), "{error}");
    }

    #[test]
    fn a_key_that_is_not_text_is_refused_without_showing_it() {
        let why = toml::from_str::<Settings>("key = 123456").unwrap_err();
        assert!(!why.message().contains("123456"), "{why}");
    }

    /// What a service that refuses the key `FAKE-KEY/123` with `reply` shows.
    fn refusal(reply: &'static str) -> String {
        use std::io::{BufRead, BufReader, Read};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let (mut stream, _) = server.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            reader.read_exact(&mut vec![0; length]).unwrap();
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        });
        let mut api = api(&format!("http://127.0.0.1:{port}/v1"));
        api.key = Some(Key::Literal(Secret("FAKE-KEY/123".into())));
        let error = Engine::Api(api).translate("hello").unwrap_err();
        assert!(!error.to_string().contains("FAKE-KEY"), "{error}");
        assert!(error.to_string().contains("401"), "{error}");
        error.to_string()
    }

    #[test]
    fn a_missing_key_is_named_before_anything_is_sent() {
        let mut missing = api("http://127.0.0.1:9/v1");
        missing.key = Some(Key::Env("LEAF_TEST_KEY_THAT_IS_NOT_SET".into()));
        let error = Engine::Api(missing).translate("hello").unwrap_err();
        assert!(
            error.to_string().contains("LEAF_TEST_KEY_THAT_IS_NOT_SET"),
            "{error}"
        );
    }
}
