//! Reading a page in another language. `[reader] translate_engine` picks what
//! translates: a command (`cmd`, set in `[reader] translate`) that gets the
//! page's markdown on stdin and answers with its translation on stdout, so
//! any tool can translate; or a chat completions API (`openai-compatible`,
//! set in `[translate]`), which OpenAI, Ollama and others speak. The reader
//! shows the translation in place of the page, or block by block under the
//! original.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::LazyLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
const API_TIMEOUT: Duration = Duration::from_secs(120);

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
    /// The environment variable holding the API key. Left out for a server that needs none.
    pub key_env: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            engine: EngineKind::default(),
            to: None,
            command: Vec::new(),
            model: None,
            url: DEFAULT_URL.to_owned(),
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
                    key_env: self.key_env.clone(),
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
    pub key_env: Option<String>,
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
        if let Some(name) = &self.key_env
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
                .timeout_global(Some(API_TIMEOUT))
                .build()
                .into()
        });
        let host = self.host();
        let key = match &self.key_env {
            Some(name) => Some(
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
        let url = format!("{}/chat/completions", self.url.trim_end_matches('/'));
        let mut request = AGENT
            .post(&url)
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
        let reply = response.body_mut().read_to_string().map_err(network)?;
        if !status.is_success() {
            let detail = serde_json::from_str::<serde_json::Value>(&reply)
                .ok()
                .and_then(|json| json["error"]["message"].as_str().map(str::to_owned))
                .unwrap_or_else(|| reply.chars().take(200).collect());
            return Err(TranslateFailed::Api {
                host,
                status: status.as_u16(),
                detail: detail.trim().to_owned(),
            });
        }
        serde_json::from_str::<serde_json::Value>(&reply)
            .ok()
            .and_then(|json| {
                json["choices"][0]["message"]["content"]
                    .as_str()
                    .map(str::to_owned)
            })
            .ok_or(TranslateFailed::Reply { host })
    }
}

/// What translates a page, as the settings resolve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Engine {
    Command(Vec<String>),
    Api(Api),
}

impl Engine {
    /// Where the page's text goes, for telling the reader.
    pub fn destination(&self) -> String {
        match self {
            Engine::Command(command) => command[0].clone(),
            Engine::Api(api) => api.host(),
        }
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
        "{name} isn't set, so the key for the translate API is missing. Export it, then press w again"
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
    #[error("could not start {program}: {source}")]
    Start { program: String, source: io::Error },
    #[error("{program} failed ({status}): {stderr}")]
    Exit {
        program: String,
        status: std::process::ExitStatus,
        stderr: String,
    },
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

/// What a page looks like in a mode right now.
pub enum Shown {
    Ready(Rc<str>),
    /// Some chunks are translated; the rest still show the original.
    Partial {
        text: Rc<str>,
        done: usize,
        total: usize,
    },
    Failed(TranslateFailed),
}

/// A chunk waiting for a free command.
struct Task {
    page: u64,
    index: usize,
    text: String,
}

/// The chunks waiting, and how many workers are taking them.
#[derive(Default)]
struct Queue {
    tasks: VecDeque<Task>,
    workers: usize,
}

type Answer = (u64, usize, Result<String, TranslateFailed>);

/// One page's chunks and the translations that came back.
struct Job {
    chunks: Vec<String>,
    translated: Vec<Option<String>>,
    /// Queued or running, so not to be asked for again.
    asked: Vec<bool>,
}

impl Job {
    fn done(&self) -> usize {
        self.translated.iter().filter(|t| t.is_some()).count()
    }

    fn show(&self, mode: Mode) -> String {
        let parts = self
            .chunks
            .iter()
            .zip(&self.translated)
            .map(|(chunk, t)| match (t, mode) {
                (Some(t), Mode::Both) => interleave(chunk, t),
                (Some(t), _) => t.trim().to_owned(),
                (None, _) => chunk.clone(),
            });
        parts.collect::<Vec<_>>().join("\n\n")
    }
}

/// Runs the translate command off the main thread, at most `PARALLEL` at
/// once, so the reader keeps answering keys and shows each chunk as it
/// comes back. A chunk is only sent once while the document is open.
pub struct Translator {
    engine: Engine,
    queue: Arc<Mutex<Queue>>,
    tx: Sender<Answer>,
    answers: Receiver<Answer>,
    jobs: RefCell<HashMap<u64, Job>>,
    failed: RefCell<Option<TranslateFailed>>,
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
            failed: RefCell::default(),
        }
    }

    /// Where the page's text goes, for telling the reader.
    pub fn destination(&self) -> String {
        self.engine.destination()
    }

    /// The page as `mode` shows it, asking for the chunks not yet translated.
    /// A failed chunk is told once; asking again tries it again.
    pub fn show(&self, mode: Mode, page: Rc<str>) -> Shown {
        if mode == Mode::Original {
            return Shown::Ready(page);
        }
        if let Some(error) = self.failed.borrow_mut().take() {
            return Shown::Failed(error);
        }
        let key = key(&page);
        let mut jobs = self.jobs.borrow_mut();
        let job = jobs.entry(key).or_insert_with(|| {
            let chunks = chunks(&page);
            Job {
                translated: vec![None; chunks.len()],
                asked: vec![false; chunks.len()],
                chunks,
            }
        });
        for index in 0..job.chunks.len() {
            if job.translated[index].is_none() && !job.asked[index] {
                job.asked[index] = true;
                self.ask(Task {
                    page: key,
                    index,
                    text: job.chunks[index].clone(),
                });
            }
        }
        let (done, total) = (job.done(), job.chunks.len());
        let text: Rc<str> = job.show(mode).into();
        if done == total {
            Shown::Ready(text)
        } else {
            Shown::Partial { text, done, total }
        }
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

    /// Drops the chunks still waiting for a command. Those already running
    /// finish and are kept.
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

    /// Whether a chunk is queued or running.
    pub fn busy(&self) -> bool {
        let jobs = self.jobs.borrow();
        jobs.values().any(|job| {
            job.asked
                .iter()
                .zip(&job.translated)
                .any(|(asked, t)| *asked && t.is_none())
        })
    }

    /// Collects the chunks that came back. True when one did, so the page
    /// should be laid out again.
    pub fn receive(&self) -> bool {
        let mut arrived = false;
        let mut jobs = self.jobs.borrow_mut();
        while let Ok((page, index, answer)) = self.answers.try_recv() {
            arrived = true;
            let Some(job) = jobs.get_mut(&page) else {
                continue;
            };
            job.asked[index] = false;
            match answer {
                Ok(text) => job.translated[index] = Some(text),
                Err(error) => *self.failed.borrow_mut() = Some(error),
            }
        }
        arrived
    }
}

/// Takes chunks from the queue until it's empty. The worker count drops
/// under the same lock that finds the queue empty, so a chunk queued just
/// then starts a new worker instead of waiting for this one.
fn work(queue: &Mutex<Queue>, tx: &Sender<Answer>, engine: &Engine) {
    loop {
        let task = {
            let Ok(mut queue) = queue.lock() else {
                return;
            };
            match queue.tasks.pop_front() {
                Some(task) => task,
                None => {
                    queue.workers -= 1;
                    return;
                }
            }
        };
        let answer = engine.translate(&task.text);
        if tx.send((task.page, task.index, answer)).is_err() {
            if let Ok(mut queue) = queue.lock() {
                queue.workers -= 1;
            }
            return;
        }
    }
}

fn key(page: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    page.hash(&mut hasher);
    hasher.finish()
}

/// The page cut into runs of whole blocks, each about `CHUNK_CHARS` long.
fn chunks(page: &str) -> Vec<String> {
    let mut chunks: Vec<String> = Vec::new();
    for block in blocks(page) {
        match chunks.last_mut() {
            Some(last) if last.len() + block.len() < CHUNK_CHARS => {
                last.push_str("\n\n");
                last.push_str(block);
            }
            _ => chunks.push(block.to_owned()),
        }
    }
    chunks
}

/// Sends `input` to `command` on stdin and returns what it prints.
fn run(command: &[String], input: &str) -> Result<String, TranslateFailed> {
    let program = command[0].clone();
    let mut child = Command::new(&program)
        .args(&command[1..])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|source| TranslateFailed::Start {
            program: program.clone(),
            source,
        })?;
    // Written from another thread, so a command that prints before it has
    // read everything can't leave both sides waiting on a full pipe.
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = input.to_owned();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(input.as_bytes());
    });
    let output = child
        .wait_with_output()
        .map_err(|source| TranslateFailed::Start {
            program: program.clone(),
            source,
        })?;
    let _ = writer.join();
    if !output.status.success() {
        return Err(TranslateFailed::Exit {
            program,
            status: output.status,
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_owned(),
        });
    }
    String::from_utf8(output.stdout).map_err(|_| TranslateFailed::NotText { program })
}

/// Each block of `original` followed by the matching block of `translated`.
/// A block the translation left as it was, such as code, shows once. When
/// the two don't have the same number of blocks they can't be paired, so the
/// whole translation follows the whole original.
pub fn interleave(original: &str, translated: &str) -> String {
    let left = blocks(original);
    let right = blocks(translated);
    if left.len() != right.len() {
        return format!("{}\n\n---\n\n{}", original.trim_end(), translated.trim());
    }
    let mut out = Vec::new();
    for (a, b) in left.into_iter().zip(right) {
        out.push(a);
        if a.trim() != b.trim() {
            out.push(b);
        }
    }
    out.join("\n\n")
}

/// Markdown cut at blank lines, keeping a fenced block whole even when it
/// holds blank lines.
fn blocks(markdown: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let mut start: Option<usize> = None;
    let mut fence: Option<&str> = None;
    let mut at = 0;
    for line in markdown.split_inclusive('\n') {
        let trimmed = line.trim();
        if let Some(open) = fence {
            if trimmed.starts_with(open) {
                fence = None;
            }
        } else if trimmed.is_empty() {
            if let Some(from) = start.take() {
                blocks.push(markdown[from..at].trim_end());
            }
        } else {
            start.get_or_insert(at);
            for marker in ["```", "~~~", "$$"] {
                if trimmed.starts_with(marker)
                    && !(marker == "$$" && trimmed.len() > 2 && trimmed.ends_with("$$"))
                {
                    fence = Some(marker);
                    break;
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

    fn sh(script: &str) -> Engine {
        Engine::Command(vec!["sh".into(), "-c".into(), script.into()])
    }

    /// Waits for the page's translation the way the reader does.
    fn settle(translator: &Translator, mode: Mode, page: &str) -> Shown {
        loop {
            match translator.show(mode, page.into()) {
                Shown::Partial { .. } => {
                    while !translator.receive() {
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
        assert!(!translator.receive());
    }

    #[test]
    fn both_pairs_the_page_with_its_translation_once_it_arrives() {
        let translator = Translator::new(sh("tr a-z A-Z"));
        let shown = text(settle(&translator, Mode::Both, "one\n\ntwo"));
        assert_eq!(shown, "one\n\nONE\n\ntwo\n\nTWO");
    }

    #[test]
    fn both_shows_each_block_under_its_translation_and_code_once() {
        let shown = interleave(
            "one\n\n```\nx\n\ny\n```\n\ntwo",
            "uno\n\n```\nx\n\ny\n```\n\ndos",
        );
        assert_eq!(shown, "one\n\nuno\n\n```\nx\n\ny\n```\n\ntwo\n\ndos");
    }

    #[test]
    fn blocks_that_dont_pair_up_show_the_whole_translation_after_the_original() {
        let shown = interleave("one\n\ntwo", "uno dos");
        assert_eq!(shown, "one\n\ntwo\n\n---\n\nuno dos");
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
        assert!(chunks.iter().all(|c| c.len() < CHUNK_CHARS));
        assert_eq!(chunks.join("\n\n"), page);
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
        while !translator.receive() {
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
            key_env: Some("OPENAI_API_KEY".into()),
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
        named.key_env = Some("A=B".into());
        assert!(named.check().is_err());
        named.key_env = None;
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
            (api.to.as_str(), api.model.as_str(), api.key_env),
            ("Japanese", "m", None)
        );
        let error = settings("engine = \"openai-compatible\"\nto = \"Japanese\"")
            .engine()
            .unwrap_err();
        assert!(error.contains("translate.model"), "{error}");
        assert!(toml::from_str::<Settings>("engine = \"google\"").is_err());
    }

    #[test]
    fn the_destination_is_the_program_or_the_api_host() {
        assert_eq!(
            Engine::Api(api("https://api.openai.com/v1")).destination(),
            "api.openai.com"
        );
        assert_eq!(sh("cat").destination(), "sh");
    }

    #[test]
    fn the_api_gets_the_page_with_the_key_and_its_reply_is_the_translation() {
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
        // Set for this test only; no other test reads it.
        unsafe { std::env::set_var("LEAF_TEST_TRANSLATE_KEY", "secret") };
        let mut api = api(&format!("http://127.0.0.1:{port}/v1/"));
        api.key_env = Some("LEAF_TEST_TRANSLATE_KEY".into());
        let translated = Engine::Api(api).translate("hello").unwrap();
        let (head, body) = seen.join().unwrap();
        assert_eq!(translated, "你好");
        assert!(head.starts_with("POST /v1/chat/completions "), "{head}");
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
    fn a_failing_api_says_what_it_answered() {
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
            let reply = r#"{"error":{"message":"Incorrect API key"}}"#;
            write!(
                stream,
                "HTTP/1.1 401 Unauthorized\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        });
        let mut api = api(&format!("http://127.0.0.1:{port}/v1"));
        api.key_env = None;
        let error = Engine::Api(api).translate("hello").unwrap_err();
        assert!(error.to_string().contains("401"), "{error}");
        assert!(error.to_string().contains("Incorrect API key"), "{error}");
    }

    #[test]
    fn a_missing_key_is_named_before_anything_is_sent() {
        let mut missing = api("http://127.0.0.1:9/v1");
        missing.key_env = Some("LEAF_TEST_KEY_THAT_IS_NOT_SET".into());
        let error = Engine::Api(missing).translate("hello").unwrap_err();
        assert!(
            error.to_string().contains("LEAF_TEST_KEY_THAT_IS_NOT_SET"),
            "{error}"
        );
    }
}
