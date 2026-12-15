//! `leaf docs`: open a publisher's manual in the reader. The topic index
//! stays with the reader as it moves between pages of the same manual.

use std::io::{self, IsTerminal};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use crossterm::event::{self, Event, KeyEventKind};
use dom_query::Document;
use url::Url;

use crate::article::{self, Content};
use crate::doc::Doc;
use crate::docindex::{self, Entry, Index, LookupFailed, Target, clean, web_url};
use crate::host::Host;
use crate::popover::{self, Edit};
use crate::textbox::TextBox;

const USAGE: &str = "Usage: leaf docs [--here] <name | url> [topic ...]
  leaf docs neovim
  leaf docs neovim keymaps
  leaf docs axum http handler
  leaf docs https://neovim.io/doc/user/lua-guide/#lua-guide-mappings

Open the docs beside you in Rex, tmux or Herdr. Use --here for this pane.
F searches topics, f finds text on the page. Select text and press @ to ask your agent.";

#[derive(Debug, thiserror::Error)]
pub enum DocsFailed {
    #[error(transparent)]
    Lookup(#[from] LookupFailed),
    #[error(transparent)]
    Read(#[from] article::ArticleFailed),
    #[error(
        "The documentation picker could not read the terminal ({0}). Run `leaf docs` in a terminal."
    )]
    Terminal(#[from] io::Error),
}

pub fn command(args: &[String]) -> ExitCode {
    if matches!(args, [flag] if matches!(flag.as_str(), "help" | "-h" | "--help")) {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let (here, split, words) = match args {
        [flag, rest @ ..] if flag == "--here" => (true, false, rest),
        [flag, rest @ ..] if flag == "--docs-pane" => (true, true, rest),
        _ => (false, false, args),
    };
    let interactive = io::stdout().is_terminal() && io::stdin().is_terminal();
    let query = if split && words.is_empty() && interactive {
        eprintln!("Open docs. Try `neovim keymaps`, `axum http handler` or a documentation URL.");
        eprint!("Name and topic or URL (enter to cancel): ");
        let mut line = String::new();
        if let Err(error) = io::stdin().read_line(&mut line) {
            eprintln!("leaf: {}", DocsFailed::Terminal(error));
            return ExitCode::FAILURE;
        }
        if line.trim().is_empty() {
            return ExitCode::SUCCESS;
        }
        line.trim().to_owned()
    } else {
        words.join(" ")
    };
    if query.trim().is_empty()
        || query.trim_start().starts_with('-')
        || query.chars().any(char::is_control)
    {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if !here && let Some(host) = Host::detect() {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("leaf"));
        let dir = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let argv = [
            exe.to_string_lossy().into_owned(),
            "docs".into(),
            "--docs-pane".into(),
            query.clone(),
        ];
        match host.split_beside(None, &dir, "docs", &argv) {
            Ok(_) => return ExitCode::SUCCESS,
            Err(why) => {
                eprintln!("leaf: Could not open a docs pane ({why}). Opening here instead.")
            }
        }
    }
    if interactive {
        eprint!("Looking up documentation…");
    }
    let result = lookup(&query, interactive);
    if interactive {
        eprint!("\r\x1b[K");
    }
    let code = match result {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(page)) if interactive => crate::open_docs(page),
        Ok(Some(page)) => {
            println!("{}", page.guide.url);
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("leaf: {error}");
            ExitCode::FAILURE
        }
    };
    if split && code != ExitCode::SUCCESS && interactive {
        eprintln!("Press enter to close this pane.");
        let _ = io::stdin().read_line(&mut String::new());
    }
    code
}

fn pick<'a>(
    entries: &'a [Entry],
    prompt: &str,
    interactive: bool,
) -> Result<Option<&'a Entry>, DocsFailed> {
    if let [entry] = entries {
        return Ok(Some(entry));
    }
    if !interactive {
        for entry in entries {
            println!("{}\t{}", entry.label, entry.target.resolve()?);
        }
        return Ok(None);
    }
    let mut terminal = ratatui::init();
    let mut typed = TextBox::default();
    let mut selected = 0;
    let result = (|| loop {
        let filter = typed.text().to_lowercase();
        let visible: Vec<_> = entries
            .iter()
            .filter(|e| {
                e.label.to_lowercase().contains(&filter)
                    || e.target.detail().to_lowercase().contains(&filter)
            })
            .collect();
        selected = selected.min(visible.len().saturating_sub(1));
        let section = popover::Section {
            title: prompt.into(),
            rows: visible
                .iter()
                .map(|e| popover::Row {
                    icon: "",
                    label: e.label.clone(),
                    detail: e.target.short_detail(32),
                    checked: false,
                })
                .collect(),
        };
        terminal.draw(|f| {
            popover::draw(
                f,
                &popover::View {
                    chip: "Docs",
                    typed: &typed,
                    placeholder: "Filter results…",
                    sections: &[section],
                    selected,
                    empty: "No matching manual.",
                    footer: "↑/↓ pick · enter open · esc cancel",
                },
            )
        })?;
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind == KeyEventKind::Release {
            continue;
        }
        match popover::edit(
            key.code,
            key.modifiers,
            &mut typed,
            &mut selected,
            visible.len(),
        ) {
            Edit::Quit => return Ok(None),
            Edit::Choose if !visible.is_empty() => return Ok(visible.get(selected).copied()),
            _ => {}
        }
    })();
    ratatui::restore();
    result
}

fn lookup(query: &str, interactive: bool) -> Result<Option<Page>, DocsFailed> {
    let (entries, topic) = docindex::sources(query)?;
    let Some(source) = pick(&entries, "Which documentation?", interactive)? else {
        return Ok(None);
    };
    let mut index = Index::default();
    let mut provider = Some(source.target.clone());
    let mut landing = None;
    if matches!(source.target, Target::Web(_)) {
        let mut page = Fetched::load(&source.target)?;
        index.extend(std::mem::take(&mut page.links));
        provider = (!matches!(page.content, Body::File(Content::Pdf(_))))
            .then(|| Target::Web(page.base.clone()));
        landing = Some(page);
    }
    let mut find = None;
    if !topic.is_empty() {
        let mut choices = index.choices(&topic);
        if !matches!(choices.as_slice(), [entry] if entry.direct_match(&topic))
            && let Some(extra) = &provider
            && let Ok(entries) = extra.topics()
        {
            index.extend(entries);
            provider = None;
            choices = index.choices(&topic);
        }
        if choices.is_empty() {
            find = Some(Jump::Text(topic));
        } else if let Some(entry) = pick(&choices, "Which topic?", interactive)? {
            landing = Some(Fetched::load(&entry.target)?);
        } else {
            return Ok(None);
        }
    }
    let page = match landing {
        Some(page) => page,
        None => Fetched::load(&source.target)?,
    };
    index.extend([source.clone()]);
    let mut guide = Guide::new(page.url.clone(), index, provider);
    let doc = page.open(&mut guide)?;
    if find.is_some() {
        guide.jump = find;
    }
    Ok(Some(Page { doc, guide }))
}

pub struct Page {
    pub doc: Doc,
    pub guide: Guide,
}

pub fn recent_url(key: &str) -> Option<&str> {
    key.strip_prefix("docs:").filter(|s| crate::is_url(s))
}

pub enum Jump {
    Markdown(usize),
    Heading(String),
    Text(String),
}

pub struct Guide {
    pub url: Url,
    pub base: Url,
    pub index: Index,
    pub jump: Option<Jump>,
    provider: Option<Target>,
    extra: Option<Receiver<Result<Vec<Entry>, LookupFailed>>>,
}

impl Guide {
    fn new(url: Url, index: Index, provider: Option<Target>) -> Self {
        Self {
            base: url.clone(),
            url,
            index,
            jump: None,
            provider,
            extra: None,
        }
    }

    pub fn key(&self) -> String {
        format!("docs:{}", &self.url[..url::Position::AfterQuery])
    }

    pub fn search(&mut self) {
        if self.extra.is_none()
            && let Some(provider) = self.provider.clone()
        {
            let (tx, rx) = mpsc::channel();
            self.extra = Some(rx);
            std::thread::spawn(move || {
                let _ = tx.send(provider.topics());
            });
        }
    }

    pub fn loading(&self) -> bool {
        self.extra.is_some()
    }

    pub fn limited(&self) -> bool {
        self.provider.is_some() && self.extra.is_none()
    }

    pub fn receive(&mut self) -> bool {
        let Some(extra) = &self.extra else {
            return false;
        };
        match extra.try_recv() {
            Ok(Ok(entries)) => {
                self.provider = None;
                self.index.extend(entries);
            }
            Err(TryRecvError::Empty) => return false,
            Ok(Err(_)) | Err(TryRecvError::Disconnected) => {}
        }
        self.extra = None;
        true
    }

    pub fn link(&self, href: &str) -> Option<Url> {
        let base = if href.starts_with('#') {
            &self.url
        } else {
            &self.base
        };
        docindex::same_site(base, href)
    }
}

pub struct Fetched {
    url: Url,
    base: Url,
    content: Body,
    links: Vec<Entry>,
    jump: Option<Jump>,
}

enum Body {
    Html { title: String, markdown: String },
    File(Content),
}

impl Fetched {
    fn load(target: &Target) -> Result<Self, DocsFailed> {
        let link = target.resolve()?;
        let mut page = article::fetch(link.as_str(), article::Purpose::Docs)?;
        if let Some(url) = forwarding_page(&page) {
            page = article::fetch(url.as_str(), article::Purpose::Docs)?;
        }
        Self::prepare(link, page)
    }

    fn prepare(link: Url, page: article::Download) -> Result<Self, DocsFailed> {
        let base = page.url;
        let url = if link.host_str() == Some("github.com")
            && base.host_str() == Some("raw.githubusercontent.com")
        {
            link
        } else {
            base.clone()
        };
        let tag = url
            .fragment()
            .filter(|s| !s.is_empty())
            .map(article::percent_decode);
        let mut jump = tag.as_ref().map(|tag| Jump::Heading(tag.clone()));
        let mut links = Vec::new();
        let content = match page.content {
            Content::Html(html) => {
                let doc = Document::from(html);
                links = docindex::html_links(&doc, &base);
                let (title, markdown, offset) = from_html(&doc, &base, tag.as_deref())?;
                if let Some(byte) = offset {
                    jump = Some(Jump::Markdown(byte));
                }
                Body::Html { title, markdown }
            }
            Content::Markdown(text) => {
                links = docindex::markdown_links(&text, &base);
                Body::File(Content::Markdown(text))
            }
            pdf => Body::File(pdf),
        };
        Ok(Self {
            url,
            base,
            content,
            links,
            jump,
        })
    }

    pub fn request(target: Target) -> Receiver<Result<Self, DocsFailed>> {
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(Self::load(&target));
        });
        rx
    }

    pub fn open(self, guide: &mut Guide) -> Result<Doc, DocsFailed> {
        let mut doc = match self.content {
            Body::Html { title, markdown } => Doc::whole(title, markdown),
            Body::File(content) => article::Download {
                url: self.base.clone(),
                content,
            }
            .into_doc()?,
        };
        doc.title = clean(&doc.title);
        guide.index.extend(self.links);
        guide.base = self.base;
        guide.url = self.url;
        guide.jump = self.jump;
        Ok(doc)
    }
}

fn forwarding_page(page: &article::Download) -> Option<Url> {
    let mut url = match &page.content {
        Content::Markdown(path)
            if page.url.host_str() == Some("raw.githubusercontent.com")
                && page.url.path().ends_with("/README.md")
                && path.ends_with("/README.md")
                && !path.chars().any(char::is_whitespace)
                && !path.contains(':') =>
        {
            docindex::related(&page.url, path)?
        }
        Content::Html(html) if html.len() < 4096 => {
            let doc = Document::from(html.as_str());
            let redirect = doc.select("meta[http-equiv]").iter().find(|meta| {
                meta.attr("http-equiv")
                    .is_some_and(|v| v.eq_ignore_ascii_case("refresh"))
            })?;
            let content = redirect.attr("content")?;
            let (delay, destination) = content.split_once(';')?;
            let (name, href) = destination.split_once('=')?;
            if delay.trim() != "0" || !name.trim().eq_ignore_ascii_case("url") {
                return None;
            }
            docindex::related(&page.url, href.trim().trim_matches(['\'', '"']))?
        }
        _ => return None,
    };
    if url.fragment().is_none() {
        url.set_fragment(page.url.fragment());
    }
    Some(url)
}

fn from_html(
    doc: &Document,
    base: &Url,
    fragment: Option<&str>,
) -> Result<(String, String, Option<usize>), article::ArticleFailed> {
    let title = clean(&doc.select("title").first().text());
    let title = if title.is_empty() {
        base.host_str().unwrap_or_default().to_owned()
    } else {
        title
    };
    let body = [
        ".help-body .col-wide",
        ".manual-text",
        "main",
        "[role=main]",
        "article",
        "#content",
        "body",
    ]
    .iter()
    .map(|selector| doc.select(selector).first())
    .find(|s| s.exists())
    .ok_or_else(|| article::ArticleFailed::NotReadable {
        url: base.to_string(),
    })?;
    const MARK: &str = "\u{e000}leafdocstart\u{e001}";
    if let Some(tag) = fragment
        && let Some(target) = body
            .select("[id], a[name]")
            .iter()
            .find(|s| s.attr("id").or_else(|| s.attr("name")).as_deref() == Some(tag))
    {
        let heading = target
            .ancestors(None)
            .filter("h1,h2,h3,h4,h5,h6,.help-tag-heading")
            .first();
        if heading.exists() {
            heading.prepend_html(MARK);
        } else {
            target.prepend_html(MARK);
        }
    }
    body.select("nav, footer, aside, button, .sidebar, .breadcrumbs, .help-heading-tags, .help-tag-right, .doc-anchor, a.anchor, a.headerlink, [aria-hidden=true]").remove();
    body.select(".rustdoc-breadcrumbs, .main-heading .sub-heading, summary.hideme, a.src, a:has(img[src*='shields.io']), a:has(img[alt*='Status']), a:has(img[src*='/badge/'])").remove();
    body.select("pre, code").strip_elements(&["a"]);
    body.select("h1.Sh").rename("h2");
    body.select("pre.rust > code").add_class("language-rust");
    for img in body.select("img[src]").iter() {
        if let Some(src) = img.attr("src")
            && let Ok(url) = base.join(&src)
            && web_url(url.as_str()).is_some()
        {
            img.set_attr("src", url.as_str());
        }
    }
    let mut markdown = crate::html::to_markdown(&body.html()).ok_or_else(|| {
        article::ArticleFailed::NotReadable {
            url: base.to_string(),
        }
    })?;
    let byte = markdown.find(MARK);
    if let Some(start) = byte {
        markdown.replace_range(start..start + MARK.len(), "");
    }
    Ok((title, markdown, byte))
}

#[cfg(test)]
pub fn fixture(address: &str, content: Content) -> Page {
    let url = Url::parse(address).unwrap();
    let mut guide = Guide::new(url.clone(), Index::default(), None);
    let fetched = Fetched::prepare(url.clone(), article::Download { url, content }).unwrap();
    let doc = fetched.open(&mut guide).unwrap();
    Page { doc, guide }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_tags_jump_to_the_heading_and_navigation_is_searchable_but_not_read_aloud() {
        let page = fixture("https://neovim.io/doc/user/lua-guide/#lua-guide-mappings", Content::Html(
            r##"<title>Using Lua in Nvim</title>
            <nav><a href="/doc/user/lsp/">LSP</a></nav>
            <div class="help-body"><div class="col-wide">
            <h1>Lua guide</h1><p>A short introduction.</p>
            <h2>Mappings<span class="help-heading-tags"><span id="lua-guide-mappings">tag</span></span></h2>
            <p>Try <a href="../lua/#vim.keymap.set()">vim.keymap.set()</a>.</p>
            <pre><code>vim.keymap.set('n', 'x', print)</code></pre>
            <script>unwanted()</script></div></div>"##.into()
        ));
        let text = page.doc.source.page(0);
        assert_eq!(page.doc.title, "Using Lua in Nvim");
        let Some(Jump::Markdown(byte)) = page.guide.jump else {
            panic!("missing jump")
        };
        assert!(text[byte..].starts_with("Mappings"), "{text}");
        assert!(!text.contains("LSP") && !text.contains("unwanted") && !text.contains("tag"));
        assert!(text.contains("vim.keymap.set('n', 'x', print)"));
        assert_eq!(
            page.guide.index.search("lsp")[0]
                .target
                .resolve()
                .unwrap()
                .path(),
            "/doc/user/lsp/"
        );
    }

    #[test]
    fn a_rustdoc_signature_reads_as_code_not_markdown_links() {
        let page = fixture(
            "https://docs.rs/tool/latest/tool/",
            Content::Html(
                r#"<main><h1>Router<button>Copy item path</button></h1>
            <details><summary class="hideme">Expand description</summary>
            <pre class="rust"><code>pub struct Router&lt;S = <a href="/type">()</a>&gt;</code></pre>
            <p>Keep this shorter paragraph too.</p></details>
            <img src="diagram.png" alt="Overview"></main>"#
                    .into(),
            ),
        );
        let text = page.doc.source.page(0);
        assert!(text.contains("pub struct Router<S = ()>"), "{text}");
        assert!(!text.contains("Expand description") && !text.contains("Copy item"));
        assert!(text.contains("Keep this shorter paragraph too."));
        assert!(text.contains("https://docs.rs/tool/latest/tool/diagram.png"));
    }

    #[test]
    fn redirects_set_the_base_and_the_agent_sees_the_github_link_not_the_raw_host() {
        let link =
            Url::parse("https://github.com/team/pkg/blob/main/docs/help.md#install").unwrap();
        let url =
            Url::parse("https://raw.githubusercontent.com/team/pkg/main/docs/help.md").unwrap();
        let page = Fetched::prepare(
            link.clone(),
            article::Download {
                url,
                content: Content::Markdown("# Install\n\n[Next](../next.md)".into()),
            },
        )
        .unwrap();
        let mut guide = Guide::new(link.clone(), Index::default(), None);
        page.open(&mut guide).unwrap();
        assert_eq!(guide.url, link);
        assert_eq!(
            guide.link("../next.md").unwrap().as_str(),
            "https://raw.githubusercontent.com/team/pkg/main/next.md"
        );
        for other in [
            "file:///tmp/local",
            "javascript:alert(1)",
            "//other.example/docs",
        ] {
            assert!(guide.link(other).is_none());
        }
    }

    #[test]
    fn a_linked_readme_on_the_raw_host_cannot_leave_its_repository_or_ref() {
        let download = |text: &str| article::Download {
            url: Url::parse("https://raw.githubusercontent.com/tokio-rs/axum/main/README.md")
                .unwrap(),
            content: Content::Markdown(text.into()),
        };
        assert_eq!(
            forwarding_page(&download("axum/README.md")).unwrap().path(),
            "/tokio-rs/axum/main/axum/README.md"
        );
        for not_a_link in [
            "../old/README.md",
            "//example.org/README.md",
            "Read axum/README.md",
            "axum/README.md\n",
        ] {
            assert!(forwarding_page(&download(not_a_link)).is_none());
        }
    }

    #[test]
    fn a_manual_can_point_to_its_first_chapter_but_not_redirect_on_a_timer_or_off_site() {
        let redirect = |content: &str| article::Download {
            url: Url::parse("https://docs.example.org/en/#setup").unwrap(),
            content: Content::Html(format!("<meta http-equiv='refresh' content='{content}'>")),
        };
        assert_eq!(
            forwarding_page(&redirect("0;url=guide/")).unwrap().as_str(),
            "https://docs.example.org/en/guide/#setup"
        );
        assert!(forwarding_page(&redirect("0;url=https://elsewhere.org")).is_none());
        assert!(forwarding_page(&redirect("15;url=/other")).is_none());
    }

    #[test]
    fn sections_share_a_docs_reading_place_separate_from_the_article() {
        let mut guide = Guide::new(
            Url::parse("https://example.org/guide?lang=en#usage").unwrap(),
            Index::default(),
            None,
        );
        let key = guide.key();
        assert_eq!(recent_url(&key), Some("https://example.org/guide?lang=en"));
        assert!(crate::picker::is_link(&key));
        guide.url.set_fragment(None);
        assert_eq!(guide.key(), key);
        assert_ne!(key, guide.url.as_str());
    }
}
