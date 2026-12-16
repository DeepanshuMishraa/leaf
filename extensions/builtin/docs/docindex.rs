//! Manuals and topics for `leaf docs`. Indexes point to a publisher's page.
//! The reader downloads that page, not a search result or a copy of the text.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use dom_query::Document;
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use serde_json::Value;
use ureq::ResponseExt;
use url::Url;

const CATALOG: &str = "https://devdocs.io/docs.json";
const MANUALS: &str = "https://documents.devdocs.io";
const NVIM: &str = "https://neovim.io/doc/user/";
const LIMIT: usize = 50_000;
const USER_AGENT: &str = concat!(
    "leaf-reader/",
    env!("CARGO_PKG_VERSION"),
    " (+",
    env!("CARGO_PKG_REPOSITORY"),
    ")"
);

#[derive(Debug, thiserror::Error)]
pub enum LookupFailed {
    #[error("Give a project name or an HTTP or HTTPS address, as in `leaf docs neovim`.")]
    Invalid,
    #[error(
        "No documentation found for {0}. Check the name or run `leaf docs <url>` with the project's documentation link."
    )]
    Missing(String),
    #[error(
        "Could not read the documentation index at {url} ({cause}). Try again or run `leaf docs <url>` with a direct link."
    )]
    Index { url: String, cause: String },
    #[error(
        "The index has no source link for {0}. Open the publisher's page with `leaf docs <url>`."
    )]
    NoSource(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
    Web(Url),
    Readme(String),
    Manual {
        slug: String,
        mtime: u64,
        path: String,
    },
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub label: String,
    pub target: Target,
}

impl Entry {
    pub fn web(label: &str, url: Url) -> Self {
        Self {
            label: clean(label),
            target: Target::Web(url),
        }
    }

    fn named(label: &str, address: &str) -> Result<Self, LookupFailed> {
        let url = web_url(address).ok_or(LookupFailed::Invalid)?;
        Ok(Self::web(label, url))
    }

    fn readme(label: &str, repo: &str) -> Option<Self> {
        let (owner, name) = repo.split_once('/')?;
        [owner, name]
            .into_iter()
            .all(|s| {
                !matches!(s, "" | "." | "..")
                    && s.chars()
                        .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))
            })
            .then(|| Self {
                label: clean(label),
                target: Target::Readme(repo.to_owned()),
            })
    }

    fn package(label: &str, url: Url) -> Self {
        if url.host_str() == Some("github.com")
            && let Some(entry) =
                Self::readme(label, url.path().trim_matches('/').trim_end_matches(".git"))
        {
            return entry;
        }
        Self::web(label, url)
    }

    pub fn direct_match(&self, query: &str) -> bool {
        self.label == query || self.label.to_lowercase() == query
    }
}

pub fn clean(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(180)
        .collect()
}

fn web_url(address: &str) -> Option<Url> {
    Url::parse(address).ok().filter(crate::article::is_web_url)
}

fn published(address: &str) -> Option<Url> {
    let url = web_url(address)?;
    let host = url.domain()?;
    (host.contains('.') && !host.ends_with(".local") && !host.ends_with(".localhost"))
        .then_some(url)
}

fn request(url: &str) -> Result<String, ureq::Error> {
    ureq::get(url)
        .config()
        .timeout_global(Some(Duration::from_secs(6)))
        .build()
        .header("user-agent", USER_AGENT)
        .call()
        .and_then(|r| {
            r.into_body()
                .with_config()
                .limit(12 * 1024 * 1024)
                .read_to_string()
        })
}

fn get(url: &str) -> Result<String, LookupFailed> {
    match request(url) {
        Err(ureq::Error::Timeout(_) | ureq::Error::StatusCode(502..=504))
            if url.starts_with(MANUALS) && url.contains('?') =>
        {
            request(url.split_once('?').map_or(url, |(file, _)| file))
        }
        result => result,
    }
    .map_err(|e| LookupFailed::Index {
        url: url.to_owned(),
        cause: e.to_string(),
    })
}

fn json(url: &str) -> Result<Value, LookupFailed> {
    serde_json::from_str(&get(url)?).map_err(|e| LookupFailed::Index {
        url: url.to_owned(),
        cause: e.to_string(),
    })
}

fn key(text: &str) -> String {
    text.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '+' | '#'))
        .flat_map(char::to_lowercase)
        .collect()
}

fn catalog(data: &Value, words: &[&str]) -> (Vec<Entry>, usize) {
    let mut matches = Vec::new();
    let mut partial = Vec::new();
    let mut seen = HashSet::new();
    let prefixes: Vec<_> = (1..=words.len().min(4))
        .map(|n| key(&words[..n].join(" ")))
        .collect();
    let mut used = 0;
    for item in data.as_array().into_iter().flatten() {
        let (Some(slug), Some(title)) = (item["slug"].as_str(), item["name"].as_str()) else {
            continue;
        };
        let family = slug.split('~').next().unwrap_or(slug);
        if !seen.insert(family)
            || !slug
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_~.".contains(c))
        {
            continue;
        }
        let names = [
            key(title),
            key(family),
            key(item["alias"].as_str().unwrap_or_default()),
            match family {
                "postgresql" => "postgres",
                "tailwindcss" => "tailwind",
                "man" => "linux",
                "go" => "golang",
                _ => "",
            }
            .to_owned(),
        ];
        let entry = || Entry {
            label: clean(title),
            target: Target::Manual {
                slug: slug.to_owned(),
                mtime: item["mtime"].as_u64().unwrap_or_default(),
                path: "index".into(),
            },
        };
        if let Some(i) = prefixes
            .iter()
            .rposition(|p| !p.is_empty() && names.contains(p))
        {
            if i + 1 > used {
                matches.clear();
                used = i + 1;
            }
            if i + 1 == used {
                matches.push(entry());
            }
        } else if prefixes[0].len() >= 3 && names[0].starts_with(&prefixes[0]) && partial.len() < 5
        {
            partial.push(entry());
        }
    }
    if matches.is_empty() {
        (partial, 0)
    } else {
        (matches, used)
    }
}

fn package_link(address: &str) -> Option<Url> {
    published(address.strip_prefix("git+").unwrap_or(address))
}

fn package(data: &Value, name: &str) -> Option<Entry> {
    if let Some(krate) = data.get("crate") {
        let id = krate["id"].as_str()?;
        if !id.eq_ignore_ascii_case(name) {
            return None;
        }
        let url = krate["documentation"]
            .as_str()
            .and_then(package_link)
            .filter(|url| url.host_str() != Some("docs.rs"))
            .or_else(|| published(&format!("https://docs.rs/{id}/latest/")))?;
        return Some(Entry::package(&format!("{id} · Rust"), url));
    }
    if let Some(info) = data.get("info") {
        let name = info["name"].as_str().filter(|n| key(n) == key(name))?;
        let links = info["project_urls"].as_object()?;
        let url = ["documentation", "docs", "homepage", "repository", "source"]
            .iter()
            .find_map(|label| {
                let (_, address) = links.iter().find(|(k, _)| k.eq_ignore_ascii_case(label))?;
                package_link(address.as_str()?)
            })?;
        return Some(Entry::package(&format!("{name} · Python"), url));
    }
    if data["deprecated"].is_string() {
        return None;
    }
    let name = data["name"]
        .as_str()
        .filter(|n| n.eq_ignore_ascii_case(name))?;
    let url = [
        &data["homepage"],
        &data["repository"]["url"],
        &data["repository"],
    ]
    .into_iter()
    .filter_map(Value::as_str)
    .filter_map(package_link)
    .find(|url| !matches!(url.host_str(), Some("www.npmjs.com" | "npmjs.com")))?;
    Some(Entry::package(&format!("{name} · npm"), url))
}

fn command_manual(name: &str) -> Option<Entry> {
    if name.starts_with('@') {
        return None;
    }
    let response = ureq::head(format!("https://manpages.debian.org/{name}.1"))
        .config()
        .timeout_global(Some(Duration::from_secs(4)))
        .build()
        .header("user-agent", USER_AGENT)
        .call()
        .ok()?;
    let url = web_url(&response.get_uri().to_string())?;
    (url.host_str() == Some("manpages.debian.org")
        && url.path().ends_with(&format!("/{name}.1.en.html")))
    .then(|| Entry::web(&format!("{name}(1) · command manual"), url))
}

fn packages(name: &str) -> Vec<Entry> {
    let npm = format!(
        "https://registry.npmjs.org/{}/latest",
        name.replace('/', "%2F")
    );
    let mut urls = vec![npm];
    if !name.starts_with('@') {
        urls.extend([
            format!("https://pypi.org/pypi/{name}/json"),
            format!("https://crates.io/api/v1/crates/{name}"),
        ]);
    }
    std::thread::scope(|s| {
        let manual = s.spawn(|| command_manual(name));
        let requests: Vec<_> = urls
            .iter()
            .map(|url| s.spawn(|| package(&json(url).ok()?, name)))
            .collect();
        let mut seen = HashSet::new();
        std::iter::once(manual)
            .chain(requests)
            .filter_map(|q| q.join().ok().flatten())
            .filter(|entry| seen.insert(entry.target.detail().trim_end_matches('/').to_owned()))
            .collect()
    })
}

fn repositories(name: &str) -> Vec<Entry> {
    let Ok(data) = json(&format!(
        "https://api.github.com/search/repositories?q={name}+in:name&sort=stars&per_page=5"
    )) else {
        return Vec::new();
    };
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            if !item["name"].as_str()?.eq_ignore_ascii_case(name) || item["fork"] == true {
                return None;
            }
            let repo = item["full_name"].as_str()?;
            Entry::readme(repo, repo)
        })
        .take(3)
        .collect()
}

pub fn sources(query: &str) -> Result<(Vec<Entry>, String), LookupFailed> {
    let words: Vec<_> = query.split_whitespace().collect();
    let first = *words.first().ok_or(LookupFailed::Invalid)?;
    let topic = words[1..].join(" ");
    if crate::is_url(first) {
        return Ok((vec![Entry::named(first, first)?], topic));
    }
    let name = first.to_ascii_lowercase();
    let fixed = match name.as_str() {
        "neovim" | "nvim" => vec![Entry::named("Neovim", NVIM)?],
        "axum" => vec![Entry::named("Axum", "https://docs.rs/axum/latest/axum/")?],
        "axiom" => vec![
            Entry::named("Axiom · observability", "https://axiom.co/docs")?,
            Entry::named("Axiom · Rust", "https://docs.rs/axiom/latest/axiom/")?,
        ],
        _ => Vec::new(),
    };
    if !fixed.is_empty() {
        return Ok((fixed, topic));
    }
    if first.contains('/') && !first.starts_with('@') {
        let entry = Entry::readme(first, first).ok_or(LookupFailed::Invalid)?;
        return Ok((vec![entry], topic));
    }
    let valid = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|c| c.is_alphanumeric() || ".-_+#".contains(c))
    };
    if !valid(first)
        && !first
            .strip_prefix('@')
            .and_then(|s| s.split_once('/'))
            .is_some_and(|(scope, pkg)| valid(scope) && valid(pkg))
    {
        return Err(LookupFailed::Invalid);
    }
    let directory = json(CATALOG);
    let (mut picks, used) = directory
        .as_ref()
        .map(|d| catalog(d, &words))
        .unwrap_or_default();
    if used > 0 {
        return Ok((picks, words[used..].join(" ")));
    }
    if name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-_.@/".contains(c))
    {
        if picks.len() < 5 {
            picks.extend(packages(&name));
            picks.truncate(5);
        }
        if picks.is_empty() && !name.starts_with('@') {
            picks = repositories(&name);
        }
    }
    if picks.is_empty() {
        directory?;
        return Err(LookupFailed::Missing(first.to_owned()));
    }
    Ok((picks, topic))
}

fn original(html: &str, fragment: Option<&str>) -> Option<Url> {
    let doc = Document::from(html);
    let href = doc
        .select("a._attribution-link[href]")
        .last()
        .attr("href")?;
    let mut url = published(&href)?;
    if fragment.is_some() {
        url.set_fragment(fragment);
    }
    Some(url)
}

impl Target {
    pub fn resolve(&self) -> Result<Url, LookupFailed> {
        self.resolve_with(get)
    }

    fn resolve_with(
        &self,
        fetch: impl FnOnce(&str) -> Result<String, LookupFailed>,
    ) -> Result<Url, LookupFailed> {
        match self {
            Self::Web(url) => Ok(url.clone()),
            Self::Readme(repo) => {
                let metadata = fetch(&format!("https://api.github.com/repos/{repo}/readme"))
                    .ok()
                    .and_then(|body| serde_json::from_str::<Value>(&body).ok());
                metadata
                    .as_ref()
                    .and_then(|data| published(data["html_url"].as_str()?))
                    .filter(|url| {
                        url.host_str() == Some("github.com")
                            && url
                                .path()
                                .to_ascii_lowercase()
                                .starts_with(&format!("/{}/blob/", repo.to_ascii_lowercase()))
                    })
                    .or_else(|| {
                        published(&format!("https://github.com/{repo}/blob/HEAD/README.md"))
                    })
                    .ok_or(LookupFailed::Invalid)
            }
            Self::Manual { slug, mtime, path } => {
                let (page, tag) = path
                    .split_once('#')
                    .map_or((path.as_str(), None), |(p, t)| (p, Some(t)));
                let page = if page.is_empty() { "index" } else { page };
                let suffix = if page.ends_with(".html") { "" } else { ".html" };
                let address = format!("{MANUALS}/{slug}/{page}{suffix}?{mtime}");
                original(&fetch(&address)?, tag).ok_or_else(|| LookupFailed::NoSource(slug.clone()))
            }
        }
    }

    pub fn detail(&self) -> String {
        match self {
            Self::Web(url) => url[url::Position::BeforeHost..].to_owned(),
            Self::Readme(repo) => format!("github.com/{repo}"),
            Self::Manual { slug, path, .. } if path == "index" => slug.clone(),
            Self::Manual { path, .. } => path.clone(),
        }
    }

    pub fn short_detail(&self, room: usize) -> String {
        let detail = self.detail();
        let len = detail.chars().count();
        if len <= room {
            return detail;
        }
        if room < 4 {
            return String::new();
        }
        let head = room / 3;
        let tail = room - head - 1;
        let mut short: String = detail.chars().take(head).collect();
        short.push('…');
        short.extend(detail.chars().skip(len - tail));
        short
    }

    fn page_name(&self) -> &str {
        let path = match self {
            Self::Web(url) if url.fragment().is_none() => url.path(),
            Self::Manual { path, .. } if !path.contains('#') => path,
            _ => return "",
        };
        path.trim_end_matches('/')
            .trim_end_matches(".html")
            .trim_end_matches("/index")
            .rsplit('/')
            .next()
            .unwrap_or_default()
    }

    pub fn topics(&self) -> Result<Vec<Entry>, LookupFailed> {
        let root = match self {
            Self::Web(url) => url,
            Self::Readme(_) => return Ok(Vec::new()),
            Self::Manual { slug, mtime, .. } => {
                let data = json(&format!("{MANUALS}/{slug}/index.json?{mtime}"))?;
                return Ok(data["entries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .take(LIMIT)
                    .filter_map(|row| {
                        Some(Entry {
                            label: clean(row["name"].as_str()?),
                            target: Target::Manual {
                                slug: slug.clone(),
                                mtime: *mtime,
                                path: row["path"].as_str()?.to_owned(),
                            },
                        })
                    })
                    .collect());
            }
        };
        if root.as_str().starts_with(NVIM) {
            let data = json(&format!("{NVIM}helptags.json"))?;
            return Ok(neovim_tags(&data));
        }
        if root.host_str() == Some("docs.rs") {
            let parts: Vec<_> = root.path().trim_start_matches('/').split('/').collect();
            if parts.len() >= 3 {
                let url = format!("https://docs.rs/{}/all.html", parts[..3].join("/"));
                let page = web_url(&url).ok_or(LookupFailed::Invalid)?;
                return Ok(html_links(&html_page(get(&url)?, &page), &page));
            }
        }
        if matches!(
            root.host_str(),
            Some("raw.githubusercontent.com" | "manpages.debian.org")
        ) {
            return Ok(Vec::new());
        }
        let index = root.join("/llms.txt").map_err(|_| LookupFailed::Invalid)?;
        if let Ok(text) = get(index.as_str()) {
            let entries = markdown_links(&text, &index, &index);
            if !entries.is_empty() {
                return Ok(entries);
            }
        }
        let map = root
            .join("/sitemap.xml")
            .map_err(|_| LookupFailed::Invalid)?;
        Ok(sitemap(&get(map.as_str())?, root))
    }
}

fn sitemap(text: &str, root: &Url) -> Vec<Entry> {
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return Vec::new();
    };
    let section = root
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .unwrap_or_default();
    doc.descendants()
        .filter(|n| n.has_tag_name("url"))
        .filter_map(|node| {
            let address = node.children().find(|c| c.has_tag_name("loc"))?.text()?;
            let url = related(root, address.trim())?;
            let path = url.path().trim_matches('/');
            if !section.is_empty() && !path.starts_with(section) {
                return None;
            }
            let label = crate::article::percent_decode(path.trim_end_matches(".html"))
                .replace(['-', '_', '/'], " ");
            Some(Entry::web(&label, url))
        })
        .take(LIMIT)
        .collect()
}

fn neovim_tags(data: &Value) -> Vec<Entry> {
    let Some(base) = web_url(NVIM) else {
        return Vec::new();
    };
    let mut entries: Vec<_> = data
        .as_object()
        .into_iter()
        .flatten()
        .take(LIMIT)
        .filter_map(|(name, path)| {
            let url = base.join(path.as_str()?).ok()?;
            url.as_str()
                .starts_with(NVIM)
                .then(|| Entry::web(name, url))
        })
        .collect();
    if let Some(mappings) = entries
        .iter()
        .find(|e| e.label == "lua-guide-mappings")
        .cloned()
    {
        for label in ["Keymaps", "Keybindings"] {
            entries.push(Entry {
                label: label.into(),
                target: mappings.target.clone(),
            });
        }
    }
    entries
}

pub fn same_site(base: &Url, href: &str) -> Option<Url> {
    let url = base.join(href).ok()?;
    if href.is_empty()
        || href == "#"
        || !crate::article::is_web_url(&url)
        || url.origin() != base.origin()
    {
        return None;
    }
    Some(url)
}

pub fn related(base: &Url, href: &str) -> Option<Url> {
    let url = same_site(base, href).filter(|url| url != base)?;
    let scope = match base.host_str() {
        Some("docs.rs") => 4,
        Some("neovim.io") if base.path().starts_with("/doc/user/") => 3,
        Some("raw.githubusercontent.com") => 4,
        _ => return Some(url),
    };
    if !url
        .path()
        .split('/')
        .take(scope)
        .eq(base.path().split('/').take(scope))
    {
        return None;
    }
    Some(url)
}

pub fn html_page(html: String, page: &Url) -> Document {
    let doc = Document::from(html);
    let base = doc.select("base[href]").iter().find_map(|node| {
        page.join(&node.attr("href")?)
            .ok()
            .filter(crate::article::is_web_url)
    });
    let base = base.as_ref().unwrap_or(page);
    for (selector, attr) in [("a[href]", "href"), ("img[src]", "src")] {
        for node in doc.select(selector).iter() {
            if let Some(href) = node.attr(attr)
                && !href.trim().is_empty()
                && !href.trim_start().starts_with('#')
                && let Ok(url) = base.join(&href)
                && crate::article::is_web_url(&url)
            {
                node.set_attr(attr, url.as_str());
            }
        }
    }
    doc
}

pub fn html_links(doc: &Document, base: &Url) -> Vec<Entry> {
    let mut links: Vec<_> = doc
        .select("a[href]")
        .nodes()
        .iter()
        .take(LIMIT)
        .filter_map(|link| {
            let url = related(base, &link.attr("href")?)?;
            let label = clean(&link.text());
            (!matches!(label.as_str(), "" | "#" | "§" | "¶" | "🔗"))
                .then(|| Entry::web(&label, url))
        })
        .collect();
    for heading in doc
        .select("h1[id], h2[id], h3[id], h4[id], h5[id], h6[id]")
        .iter()
    {
        let Some(id) = heading.attr("id") else {
            continue;
        };
        let mut url = base.clone();
        url.set_fragment(Some(&id));
        let label = clean(&heading.text());
        links.push(Entry::web(label.trim_matches(['#', '§', '¶', ' ']), url));
    }
    links
}

#[derive(Default)]
pub struct HeadingSlugs(HashMap<String, usize>);

impl HeadingSlugs {
    pub fn slug(text: &str) -> String {
        text.trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
            .map(|c| if c == ' ' { '-' } else { c })
            .collect()
    }

    pub fn next(&mut self, title: &str) -> String {
        let base = Self::slug(title);
        let mut tag = base.clone();
        while self.0.contains_key(&tag) {
            let suffix = self.0.entry(base.clone()).or_default();
            *suffix += 1;
            tag = format!("{base}-{suffix}");
        }
        self.0.insert(tag.clone(), 0);
        tag
    }
}

pub fn markdown_links(text: &str, base: &Url, source: &Url) -> Vec<Entry> {
    let mut entries = Vec::new();
    let mut label = String::new();
    let mut target = None;
    let mut heading = None;
    let mut image_depth = 0usize;
    let mut slugs = HeadingSlugs::default();
    for event in Parser::new(text) {
        if entries.len() == LIMIT {
            break;
        }
        match event {
            Event::Start(Tag::Heading { .. }) if !base.path().ends_with("/llms.txt") => {
                heading = Some(String::new());
            }
            Event::Start(Tag::Image { .. }) => image_depth += 1,
            Event::End(TagEnd::Image) => image_depth = image_depth.saturating_sub(1),
            Event::Start(Tag::Link { dest_url, .. }) => {
                let page = if dest_url.starts_with('#') {
                    source
                } else {
                    base
                };
                target = related(page, &dest_url);
                label.clear();
            }
            Event::Text(part) | Event::Code(part) => {
                if target.is_some() {
                    label.push_str(&part);
                }
                if image_depth == 0
                    && let Some(title) = &mut heading
                {
                    title.push_str(&part);
                }
            }
            Event::SoftBreak if image_depth == 0 => {
                if let Some(title) = &mut heading {
                    title.push(' ');
                }
            }
            Event::End(TagEnd::Link) => {
                if let Some(url) = target.take() {
                    entries.push(Entry::web(&label, url));
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                if let Some(title) = heading.take() {
                    let mut url = source.clone();
                    url.set_fragment(Some(&slugs.next(&title)));
                    entries.push(Entry::web(&title, url));
                }
            }
            _ => {}
        }
    }
    entries
}

#[derive(Default)]
pub struct Index {
    topics: Vec<(Entry, String)>,
    seen: HashSet<(String, Target)>,
}

impl Index {
    pub fn extend(&mut self, entries: impl IntoIterator<Item = Entry>) {
        for entry in entries {
            if self.topics.len() >= LIMIT {
                break;
            }
            let name = entry.label.to_lowercase();
            if !name.is_empty() && self.seen.insert((name.clone(), entry.target.clone())) {
                self.topics.push((entry, name));
            }
        }
    }

    pub fn search(&self, query: &str) -> Vec<&Entry> {
        if query.trim().is_empty() {
            return self.topics.iter().take(30).map(|(e, _)| e).collect();
        }
        self.ranked(query)
            .into_iter()
            .map(|(_, entry)| entry)
            .collect()
    }

    pub fn choices(&self, query: &str) -> Vec<Entry> {
        let ranked = self.ranked(query);
        let Some(&(best, _)) = ranked.first() else {
            return Vec::new();
        };
        ranked
            .into_iter()
            .take_while(|(rank, _)| *rank == best)
            .take(5)
            .map(|(_, entry)| entry.clone())
            .collect()
    }

    fn ranked(&self, query: &str) -> Vec<((u8, bool), &Entry)> {
        let typed = query.trim();
        let last = typed.split_whitespace().next_back().unwrap_or_default();
        let query = typed.to_lowercase();
        let terms: Vec<_> = query.split_whitespace().collect();
        let mut found = Vec::new();
        for (entry, name) in &self.topics {
            let short = entry.label.rsplit("::").next().unwrap_or_default();
            let rank = if entry.label == typed {
                0
            } else if short == typed {
                1
            } else if name == &query || name.trim_end_matches("()") == query {
                2
            } else if short.eq_ignore_ascii_case(&query)
                || entry.target.page_name().eq_ignore_ascii_case(&query)
                || (query.len() > 3 && name.trim_end_matches('s') == query.trim_end_matches('s'))
            {
                3
            } else if name.starts_with(&query) {
                4
            } else if name.contains(&query) {
                5
            } else if terms.len() > 1 && terms.iter().all(|t| name.contains(t)) {
                6
            } else if query.strip_prefix("http ") == Some(name.as_str()) {
                7
            } else {
                continue;
            };
            found.push(((rank, !entry.label.ends_with(last)), name.len(), entry));
        }
        found.sort_by_key(|(rank, len, _)| (*rank, *len));
        let mut seen = HashSet::new();
        found
            .into_iter()
            .filter(|(_, _, entry)| seen.insert(&entry.target))
            .take(30)
            .map(|(rank, _, entry)| (rank, entry))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn url(address: &str) -> Url {
        Url::parse(address).unwrap()
    }

    #[test]
    fn an_address_keeps_its_query_and_section_and_never_needs_a_directory() {
        let address = "https://example.org/reference?a=1&b=2#setup";
        let (entries, topic) = sources(address).unwrap();
        assert!(topic.is_empty());
        assert_eq!(entries[0].target.resolve().unwrap().as_str(), address);
        for invalid in [
            "",
            "/etc/passwd",
            "../manual",
            "file:///tmp/page",
            "ftp://example.org",
            "https://user:pw@example.org",
        ] {
            assert!(
                matches!(sources(invalid), Err(LookupFailed::Invalid)),
                "{invalid}"
            );
        }
    }

    #[test]
    fn neovim_uses_the_help_index_and_axiom_has_two_different_publishers() {
        let (entries, topic) = sources("Neovim  keymaps").unwrap();
        assert_eq!(topic, "keymaps");
        assert_eq!(entries[0].target.resolve().unwrap().as_str(), NVIM);
        let (entries, _) = sources("axiom").unwrap();
        let urls = entries
            .iter()
            .map(|e| e.target.resolve().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(urls[0].host_str(), Some("axiom.co"));
        assert_eq!(urls[1].host_str(), Some("docs.rs"));
    }

    #[test]
    fn the_longest_manual_name_wins_and_old_versions_are_not_choices() {
        let list = json!([
            {"name": "React", "slug": "react"},
            {"name": "React Native", "slug": "react_native~2", "alias": "rn", "mtime": 42},
            {"name": "React Native", "slug": "react_native~1", "alias": "rn"},
            {"name": "React Router", "slug": "react_router"},
        ]);
        let (entries, used) = catalog(&list, &["react", "native", "images"]);
        assert_eq!(used, 2);
        assert_eq!(entries.len(), 1);
        assert!(
            matches!(&entries[0].target, Target::Manual {slug, mtime: 42, ..} if slug == "react_native~2")
        );
        assert_eq!(catalog(&list, &["RN"]).0[0].label, "React Native");
        assert_eq!(catalog(&list, &["rea"]).0.len(), 3);
    }

    #[test]
    fn manual_pages_resolve_to_the_publisher_with_the_exact_case_and_anchor() {
        let html = r#"<a href="https://other.example/">Unrelated</a>
          <a class="_attribution-link" href="https://react.dev/reference/react/useEffect">Source</a>"#;
        assert_eq!(
            original(html, Some("usage")).unwrap().as_str(),
            "https://react.dev/reference/react/useEffect#usage"
        );
        assert!(
            original(
                r#"<a class="_attribution-link" href="file:///tmp/file">Source</a>"#,
                None
            )
            .is_none()
        );
        assert!(original("<p>No source</p>", None).is_none());
    }

    #[test]
    fn registries_supply_their_own_docs_or_a_repository_readme() {
        for (name, data, expected) in [
            (
                "foo",
                json!({"crate":{"id":"foo"}}),
                "https://docs.rs/foo/latest/",
            ),
            (
                "my-app",
                json!({"info":{"name":"My_App","project_urls":{"Homepage":"https://example.org/","Documentation":"https://docs.example.org/start"}}}),
                "https://docs.example.org/start",
            ),
            (
                "@team/ui",
                json!({"name":"@team/ui","repository":{"url":"git+https://github.com/team/ui.git"}}),
                "https://github.com/team/ui/blob/HEAD/README.md",
            ),
        ] {
            let entry = package(&data, name).unwrap();
            let url = entry
                .target
                .resolve_with(|api| {
                    assert_eq!(api, "https://api.github.com/repos/team/ui/readme");
                    Err(LookupFailed::Missing("team/ui".into()))
                })
                .unwrap();
            assert_eq!(url.as_str(), expected);
        }
        for home in [
            "javascript:alert(1)",
            "https://127.0.0.1/docs",
            "http://localhost/",
        ] {
            assert!(package(&json!({"name":"test", "homepage":home}), "test").is_none());
        }
    }

    #[test]
    fn repository_and_package_lookups_use_github_readme_case_and_path() {
        let (entries, _) = sources("chalk/chalk").unwrap();
        let from_package = package(
            &json!({"name":"chalk", "homepage":"https://github.com/chalk/chalk#readme"}),
            "chalk",
        )
        .unwrap();
        assert_eq!(entries[0].target, from_package.target);
        for path in ["readme.md", "README.md", "docs/Readme.md"] {
            let published = format!("https://github.com/chalk/chalk/blob/main/{path}");
            let url = from_package
                .target
                .resolve_with(|api| {
                    assert_eq!(api, "https://api.github.com/repos/chalk/chalk/readme");
                    Ok(json!({"path":path, "html_url":published}).to_string())
                })
                .unwrap();
            assert_eq!(url.as_str(), published);
            assert_eq!(
                crate::article::raw_markdown_url(url.as_str()),
                format!("https://raw.githubusercontent.com/chalk/chalk/main/{path}")
            );
        }
    }

    #[test]
    fn help_tags_keep_symbol_names_and_keymaps_opens_the_lua_guide() {
        let tags = json!({
            "lua-guide-mappings":"lua-guide/#lua-guide-mappings",
            "vim.keymap.set()":"lua/#vim.keymap.set()",
            ":map":"map/#%3Amap",
            "lua-plugin-keymaps":"lua-plugin/#lua-plugin-keymaps",
            "unrelated":"https://other.example/"
        });
        let mut index = Index::default();
        index.extend(neovim_tags(&tags));
        for (query, path) in [
            ("keymaps", "lua-guide/#lua-guide-mappings"),
            ("vim.keymap.set", "lua/#vim.keymap.set()"),
            (":map", "map/#%3Amap"),
        ] {
            assert_eq!(
                index.search(query)[0].target.resolve().unwrap().as_str(),
                format!("{NVIM}{path}")
            );
        }
        assert!(index.search("unrelated").is_empty());
    }

    #[test]
    fn rustdoc_links_stay_in_the_crate_and_repeated_links_collapse() {
        let (entries, topic) = sources("axum http handler").unwrap();
        let base = entries[0].target.resolve().unwrap();
        let page = Document::from(
            r##"<a href="/http/latest/http/">http</a>
            <a href="#handlers">Handlers</a><a href="handler/index.html">handler</a>
            <a href="handler/index.html"><code>handler</code></a>
            <a href="struct.Router.html">Router</a>"##,
        );
        let mut index = Index::default();
        index.extend(html_links(&page, &base));
        assert_eq!(
            index.search(&topic)[0].target.resolve().unwrap().as_str(),
            "https://docs.rs/axum/latest/axum/handler/index.html"
        );
        assert_eq!(index.search("handler").len(), 2);
        assert!(index.search("http").is_empty());
    }

    #[test]
    fn a_type_and_a_module_beat_a_similarly_named_macro_and_method() {
        let mut index = Index::default();
        for (label, path) in [
            ("vec", "std/macro.vec"),
            ("std::vec::Vec", "std/vec/struct.vec"),
            ("fs.cp()", "fs#cp"),
            ("File system", "fs"),
            ("tokio::time::Sleep", "time/struct.sleep"),
            ("tokio::time::sleep", "time/fn.sleep"),
        ] {
            index.extend([Entry {
                label: label.into(),
                target: Target::Manual {
                    slug: "sample".into(),
                    mtime: 5,
                    path: path.into(),
                },
            }]);
        }
        for (query, expected) in [
            ("Vec", "std::vec::Vec"),
            ("vec", "vec"),
            ("fs", "File system"),
            ("time sleep", "tokio::time::sleep"),
        ] {
            assert_eq!(index.search(query)[0].label, expected);
        }
    }

    #[test]
    fn equally_named_topics_offer_a_choice_but_a_qualified_name_opens_in_one_step() {
        let mut index = Index::default();
        for name in ["net::Client", "db::Client", "db::ClientFactory"] {
            index.extend([Entry::web(
                name,
                url(&format!("https://example.org/{name}")),
            )]);
        }
        assert_eq!(index.choices("Client").len(), 2);
        assert_eq!(index.choices("net::Client").len(), 1);
        assert!(index.choices("Missing").is_empty());
    }

    #[test]
    fn a_module_link_does_not_preempt_a_type_in_the_full_index() {
        let mut index = Index::default();
        let module = Entry::web("handler", url("https://example.org/handler/"));
        assert!(module.direct_match("handler"));
        assert!(!module.direct_match("Handler"));
        index.extend([module]);
        index.extend([Entry::web(
            "handler::Handler",
            url("https://example.org/handler/trait.Handler.html"),
        )]);
        assert_eq!(index.choices("Handler")[0].label, "handler::Handler");
        assert_eq!(index.choices("handler")[0].label, "handler");
    }

    #[test]
    fn equally_named_sections_of_one_page_stay_distinct_in_a_narrow_pane() {
        let mut index = Index::default();
        for anchor in ["client", "server"] {
            index.extend([Entry::web(
                "Setup",
                url(&format!("https://example.org/docs/guide/setup/#{anchor}")),
            )]);
        }
        let entries = index.choices("setup");
        assert_eq!(entries.len(), 2);
        assert!(entries[0].target.short_detail(24).ends_with("#client"));
        assert!(entries[1].target.short_detail(24).ends_with("#server"));
    }

    #[test]
    fn repeated_markdown_headings_are_separate_choices_even_if_a_suffix_is_taken() {
        let mut index = Index::default();
        let page = url("https://example.org/doc.md");
        index.extend(markdown_links(
            "# Setup\n\n# Setup-1\n\n# Setup\n\n# Setup",
            &page,
            &page,
        ));
        let tags: Vec<_> = index
            .choices("Setup")
            .iter()
            .map(|e| e.target.resolve().unwrap().fragment().unwrap().to_owned())
            .collect();
        assert_eq!(tags, ["setup", "setup-2", "setup-3"]);
    }

    #[test]
    fn site_indexes_resolve_relative_links_without_sending_the_reader_elsewhere() {
        let base = url("https://example.org/docs/");
        let links = markdown_links(
            "- [Use `Widgets`](widgets.md)\n- [Other](//elsewhere.org)",
            &base,
            &base,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].label, "Use Widgets");
        assert_eq!(
            links[0].target.resolve().unwrap().as_str(),
            "https://example.org/docs/widgets.md"
        );
        let map = sitemap(
            r#"<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">
            <url><loc>https://example.org/docs/install-now.html</loc></url>
            <url><loc>https://example.org/blog/launch</loc></url>
            <url><loc>https://other.example.org/docs/demo</loc></url></urlset>"#,
            &base,
        );
        assert_eq!(map.len(), 1);
        assert_eq!(map[0].label, "docs install now");
    }
}
