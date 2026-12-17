//! Browser integration via the WebExtension native-messaging protocol.
//!
//! Browser extensions run in a sandbox and cannot spawn `grimoire` directly.
//! The only supported bridge is native messaging: the browser launches a host
//! process (this module, via `grimoire browser host`) and exchanges messages
//! over stdio. Each message is a little-endian `u32` length prefix followed by
//! that many bytes of UTF-8 JSON. `grimoire browser install`
//! (`browser_setup.rs`) connects the browsers to this host.
//!
//! Request (from the extension):
//! ```json
//! { "action": "add", "input": "https://arxiv.org/abs/1706.03762", "force": false }
//! { "action": "lookup", "input": "1706.03762" }
//! { "action": "search", "query": "attention #transformers", "limit": 30 }
//! { "action": "open_pdf", "key": "vaswani-2017-attention" }
//! { "action": "update", "key": "…", "title": "…", "add_tags": ["x"], "remove_tags": ["y"] }
//! { "action": "remove", "key": "vaswani-2017-attention" }
//! { "action": "ping" }
//! ```
//! Response (to the extension):
//! ```json
//! { "ok": true, "action": "add", "status": "added", "keys": ["vaswani-2017-..."] }
//! { "ok": true, "action": "lookup", "found": { "key": "…", "title": "…", … } }
//! { "ok": true, "action": "search", "total": 2, "results": [{ "key": "…", … }] }
//! { "ok": true, "action": "open_pdf", "key": "…" }
//! { "ok": true, "action": "update", "found": { … }, "changed": ["tags"] }
//! { "ok": true, "action": "remove", "key": "…", "trash_path": "…/.trash/…" }
//! { "ok": false, "error": "…" }
//! ```
//!
//! `lookup` and `search` only read `info.toml` files; nothing touches the
//! network, so the extension can ask on every page load. `update` sends tag
//! changes as additions and removals rather than a whole list, so an edit
//! made elsewhere (the TUI, `grimoire update`) while the popup was open is
//! kept. `remove` moves the reference to `.trash`, as `grimoire remove` does.

use std::io::{self, Read, Write};
use std::path::Path;
use std::time::SystemTime;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::AddOptions;
use crate::cli::{self, ReferenceRecord};
use crate::config::{Config, default_opener};
use crate::fetch;
use crate::model::{Reference, ReferenceKind};

/// The native-messaging host name. Extensions connect with
/// `chrome.runtime.connectNative("com.grimoire.host")` (or the `browser.*`
/// equivalent). The manifest file is named `<host>.json`.
pub const HOST_NAME: &str = "com.grimoire.host";

/// Chrome/Firefox cap a single native message at 1 MiB coming from the
/// extension. Reject anything larger rather than trying to allocate it.
const MAX_MESSAGE_LEN: u32 = 1024 * 1024;

/// Search results returned when the extension does not ask for a number.
const DEFAULT_SEARCH_LIMIT: usize = 30;

/// The most search results one reply may carry. Chrome caps a reply to the
/// extension at 1 MB; a few hundred short records stay well below that.
const MAX_SEARCH_LIMIT: usize = 200;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", tag = "action")]
enum Request {
    /// Liveness/handshake check used by the extensions on startup.
    Ping,
    /// Import a DOI, arXiv ID, PubMed ID, or URL into the library.
    Add {
        input: String,
        #[serde(default)]
        force: bool,
    },
    /// Is this arXiv ID or DOI (or a URL containing one) already in the
    /// library? Or, with `key`, that exact reference. Local only, so it is
    /// cheap enough to ask on every page. `include_tags` adds every tag in
    /// the library with its count, for suggestions.
    Lookup {
        #[serde(default)]
        input: String,
        key: Option<String>,
        #[serde(default)]
        include_tags: bool,
    },
    /// Words (all must match) and `#tag`s over key, title, authors, tags,
    /// DOI, arXiv ID, publisher and ISBN. An empty query lists the most
    /// recently added references.
    Search {
        #[serde(default)]
        query: String,
        limit: Option<usize>,
    },
    /// Open a reference's PDF with the system's default PDF app.
    OpenPdf { key: String },
    /// Change a reference's title and tags.
    Update {
        key: String,
        title: Option<String>,
        #[serde(default)]
        add_tags: Vec<String>,
        #[serde(default)]
        remove_tags: Vec<String>,
    },
    /// Move a reference to the library's `.trash`.
    Remove { key: String },
}

/// A tag and how many references carry it.
#[derive(Debug, Serialize)]
struct TagCount {
    name: String,
    count: usize,
}

/// One library reference, as the extension shows it.
#[derive(Debug, Serialize)]
struct Hit {
    key: String,
    title: String,
    authors: Vec<String>,
    year: Option<u16>,
    kind: ReferenceKind,
    /// Journal or proceedings, else publisher.
    venue: Option<String>,
    tags: Vec<String>,
    doi: Option<String>,
    arxiv: Option<String>,
    /// Where the paper lives on the web: its arXiv page, else its DOI.
    url: Option<String>,
    has_pdf: bool,
}

impl Hit {
    fn from_record(record: &ReferenceRecord) -> Self {
        let reference = &record.reference;
        let url = reference
            .arxiv
            .as_deref()
            .map(|id| format!("https://arxiv.org/abs/{id}"))
            .or_else(|| {
                reference
                    .doi
                    .as_deref()
                    .map(|doi| format!("https://doi.org/{doi}"))
            });
        Hit {
            key: record.key.clone(),
            title: reference.title.clone(),
            authors: reference.authors.clone(),
            year: reference.year,
            kind: reference.kind,
            venue: reference
                .journal
                .clone()
                .or_else(|| reference.publisher.clone()),
            tags: reference.tags.clone(),
            doi: reference.doi.clone(),
            arxiv: reference.arxiv.clone(),
            url,
            has_pdf: record.pdf.is_some(),
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum Response {
    Ping {
        ok: bool,
        action: &'static str,
        version: &'static str,
    },
    Add {
        ok: bool,
        action: &'static str,
        input: String,
        status: &'static str,
        keys: Vec<String>,
    },
    Lookup {
        ok: bool,
        action: &'static str,
        input: String,
        /// The matching reference, or `null` when the library lacks it.
        found: Option<Hit>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tags: Option<Vec<TagCount>>,
    },
    Update {
        ok: bool,
        action: &'static str,
        found: Hit,
        /// The fields that changed (`title`, `tags`); empty if none did.
        changed: Vec<String>,
    },
    Remove {
        ok: bool,
        action: &'static str,
        key: String,
        title: String,
        trash_path: String,
    },
    Search {
        ok: bool,
        action: &'static str,
        query: String,
        /// Matches before `limit` was applied.
        total: usize,
        results: Vec<Hit>,
    },
    OpenPdf {
        ok: bool,
        action: &'static str,
        key: String,
    },
    Error {
        ok: bool,
        error: String,
    },
}

impl Response {
    fn error(message: impl Into<String>) -> Self {
        Response::Error {
            ok: false,
            error: message.into(),
        }
    }
}

/// Run the native-messaging host loop until the browser closes the pipe (EOF).
pub fn run(config: &Config) -> Result<()> {
    let library = config.library_dir();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = stdin.lock();
    let mut writer = stdout.lock();

    while let Some(message) = read_message(&mut reader)? {
        let response = handle(&library, &message);
        write_message(&mut writer, &response)?;
    }
    Ok(())
}

/// Dispatch one decoded message. Parse and processing failures become an error
/// response rather than tearing down the whole host connection.
fn handle(library: &Path, message: &[u8]) -> Response {
    let request: Request = match serde_json::from_slice(message) {
        Ok(request) => request,
        Err(error) => {
            // Surface the raw action name when possible to aid debugging.
            let action = serde_json::from_slice::<Value>(message)
                .ok()
                .and_then(|value| {
                    value
                        .get("action")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            return Response::error(match action {
                Some(action) => format!("Unsupported or malformed request '{action}': {error}"),
                None => format!("Malformed request: {error}"),
            });
        }
    };

    match request {
        Request::Ping => Response::Ping {
            ok: true,
            action: "ping",
            version: env!("CARGO_PKG_VERSION"),
        },
        Request::Add { input, force } => add(library, &input, force),
        Request::Lookup {
            input,
            key,
            include_tags,
        } => lookup(library, &input, key.as_deref(), include_tags).unwrap_or_else(error_response),
        Request::Search { query, limit } => {
            search(library, &query, limit).unwrap_or_else(error_response)
        }
        Request::OpenPdf { key } => open_pdf(library, &key).unwrap_or_else(error_response),
        Request::Update {
            key,
            title,
            add_tags,
            remove_tags,
        } => update(library, &key, title, add_tags, remove_tags).unwrap_or_else(error_response),
        Request::Remove { key } => remove(library, &key).unwrap_or_else(error_response),
    }
}

fn error_response(error: anyhow::Error) -> Response {
    Response::error(format!("{error:#}"))
}

fn add(library: &Path, input: &str, force: bool) -> Response {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Response::error("No input provided");
    }
    match crate::cmd_add_capture(library, trimmed, force, &AddOptions::default()) {
        Ok(keys) => Response::Add {
            ok: true,
            action: "add",
            input: trimmed.to_string(),
            status: if keys.is_empty() { "skipped" } else { "added" },
            keys,
        },
        Err(error) => Response::error(format!("{error:#}")),
    }
}

/// The identifiers a lookup can match on. arXiv versions are dropped, so
/// `1706.03762v7` finds `1706.03762`; DOIs compare case-insensitively.
#[derive(Debug, Default, PartialEq)]
struct Identifiers {
    arxiv: Option<String>,
    doi: Option<String>,
}

impl Identifiers {
    fn parse(input: &str) -> Self {
        let input = input.trim();
        if let Some(id) = fetch::detect_arxiv_id(input) {
            return Identifiers {
                arxiv: Some(unversioned(&id).to_string()),
                doi: None,
            };
        }
        // Publisher URLs put the DOI in the path; drop what follows it.
        let doi = fetch::detect_doi(input).map(|doi| {
            let doi = doi.split(['?', '#']).next().unwrap_or(&doi);
            doi.trim_end_matches(['/', '.', ',', ';']).to_lowercase()
        });
        match doi {
            // arXiv's own DOIs (10.48550/arXiv.1706.03762) name an arXiv ID.
            Some(doi) if doi.starts_with("10.48550/arxiv.") => Identifiers {
                arxiv: Some(unversioned(&doi["10.48550/arxiv.".len()..]).to_string()),
                doi: Some(doi),
            },
            doi => Identifiers { arxiv: None, doi },
        }
    }

    fn is_empty(&self) -> bool {
        self.arxiv.is_none() && self.doi.is_none()
    }

    fn matches(&self, reference: &Reference) -> bool {
        let doi = reference
            .doi
            .as_deref()
            .map(|doi| doi.trim().to_lowercase());
        if let (Some(want), Some(have)) = (&self.doi, &doi)
            && want == have
        {
            return true;
        }
        let have_arxiv = reference
            .arxiv
            .as_deref()
            .map(|id| unversioned(id.trim()).to_string())
            .or_else(|| {
                doi.as_deref()
                    .and_then(|doi| doi.strip_prefix("10.48550/arxiv."))
                    .map(|id| unversioned(id).to_string())
            });
        matches!((&self.arxiv, &have_arxiv), (Some(want), Some(have)) if want == have)
    }
}

fn unversioned(arxiv_id: &str) -> &str {
    match arxiv_id.rsplit_once('v') {
        Some((id, version))
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) =>
        {
            id
        }
        _ => arxiv_id,
    }
}

fn lookup(library: &Path, input: &str, key: Option<&str>, include_tags: bool) -> Result<Response> {
    let identifiers = Identifiers::parse(input);
    let needs_records = include_tags || (key.is_none() && !identifiers.is_empty());
    let records = if needs_records {
        cli::records(library)?.0
    } else {
        Vec::new()
    };
    let found = match key {
        Some(key) => Some(Hit::from_record(&cli::show(library, key)?)),
        None => records
            .iter()
            .filter(|_| !identifiers.is_empty())
            .find(|record| identifiers.matches(&record.reference))
            .map(Hit::from_record),
    };
    let tags = include_tags.then(|| {
        cli::tag_counts(&records)
            .into_iter()
            .map(|(name, count)| TagCount { name, count })
            .collect()
    });
    Ok(Response::Lookup {
        ok: true,
        action: "lookup",
        input: input.trim().to_string(),
        found,
        tags,
    })
}

fn update(
    library: &Path,
    key: &str,
    title: Option<String>,
    add_tags: Vec<String>,
    remove_tags: Vec<String>,
) -> Result<Response> {
    let record = cli::show(library, key)?;
    let mut updated = record.reference.clone();
    if let Some(title) = title.map(|title| title.split_whitespace().collect::<Vec<_>>().join(" ")) {
        anyhow::ensure!(!title.is_empty(), "The title cannot be empty");
        updated.title = title;
    }
    let remove_tags = cli::clean_tags(remove_tags);
    updated.tags.retain(|tag| {
        !remove_tags
            .iter()
            .any(|removed| removed.eq_ignore_ascii_case(tag.trim()))
    });
    updated.tags = cli::clean_tags(updated.tags.into_iter().chain(add_tags));

    let changed: Vec<String> = cli::changes(&record.reference, &updated)?
        .into_iter()
        .map(|change| change.field)
        .collect();
    if !changed.is_empty() {
        crate::metadata::write_info(&record.directory, &updated)?;
        crate::index::Index::open(library)?.update_metadata(key, &updated)?;
    }
    let record = ReferenceRecord {
        reference: updated,
        ..record
    };
    Ok(Response::Update {
        ok: true,
        action: "update",
        found: Hit::from_record(&record),
        changed,
    })
}

fn remove(library: &Path, key: &str) -> Result<Response> {
    let trashed = cli::trash(library, key)?;
    Ok(Response::Remove {
        ok: true,
        action: "remove",
        key: trashed.key,
        title: trashed.title,
        trash_path: trashed.trash_path.display().to_string(),
    })
}

fn search(library: &Path, query: &str, limit: Option<usize>) -> Result<Response> {
    let mut words = Vec::new();
    let mut tags = Vec::new();
    for token in query.split_whitespace() {
        match token.strip_prefix('#') {
            Some("") => {}
            Some(tag) => tags.push(tag.to_lowercase()),
            None => words.push(token.to_lowercase()),
        }
    }

    let (records, _warnings) = cli::records(library)?;
    let mut matches: Vec<(usize, SystemTime, &ReferenceRecord)> = records
        .iter()
        .filter(|record| {
            tags.iter().all(|wanted| {
                record
                    .reference
                    .tags
                    .iter()
                    .any(|tag| tag.to_lowercase() == *wanted)
            })
        })
        .filter_map(|record| {
            let text = cli::searchable_text(record);
            if !words.iter().all(|word| text.contains(word.as_str())) {
                return None;
            }
            // Words found in the title count most, then in the authors.
            let title = record.reference.title.to_lowercase();
            let authors = record.reference.authors.join(" ").to_lowercase();
            let score = words
                .iter()
                .map(|word| {
                    if title.contains(word.as_str()) {
                        3
                    } else if authors.contains(word.as_str()) {
                        2
                    } else {
                        1
                    }
                })
                .sum();
            Some((score, added_at(&record.directory), record))
        })
        .collect();
    // Best score first; among equals (and for an empty query), newest first.
    matches.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.key.cmp(&b.2.key))
    });

    let total = matches.len();
    let limit = limit
        .unwrap_or(DEFAULT_SEARCH_LIMIT)
        .clamp(1, MAX_SEARCH_LIMIT);
    Ok(Response::Search {
        ok: true,
        action: "search",
        query: query.trim().to_string(),
        total,
        results: matches
            .into_iter()
            .take(limit)
            .map(|(_, _, record)| Hit::from_record(record))
            .collect(),
    })
}

/// When a reference was added: its directory's creation time, where the
/// filesystem records one.
fn added_at(directory: &Path) -> SystemTime {
    std::fs::metadata(directory)
        .and_then(|metadata| metadata.created().or_else(|_| metadata.modified()))
        .unwrap_or(SystemTime::UNIX_EPOCH)
}

/// Opens with the platform's default app (`open` / `xdg-open`) rather than
/// the configured `reader`. The browser starts the host without a terminal,
/// so a terminal reader (for example `kitty @ launch …`) could not run here.
fn open_pdf(library: &Path, key: &str) -> Result<Response> {
    let directory = cli::reference_dir(library, key)?;
    let reference = crate::metadata::read_info(&directory)?;
    let pdf = cli::find_pdf(&directory, &reference)
        .with_context(|| format!("{key} has no PDF in the library"))?;
    let mut command = std::process::Command::new(default_opener());
    command
        .arg(&pdf)
        // stdout is the native-messaging pipe; the viewer must not write to it.
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Its own process group, so the viewer outlives this short-lived host.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command
        .spawn()
        .with_context(|| format!("Failed to run {}", default_opener()))?;
    Ok(Response::OpenPdf {
        ok: true,
        action: "open_pdf",
        key: key.to_string(),
    })
}

/// Read one length-prefixed message. Returns `Ok(None)` on a clean EOF (the
/// browser closed the port), which ends the host loop normally.
fn read_message(reader: &mut impl Read) -> Result<Option<Vec<u8>>> {
    let mut length = [0u8; 4];
    match reader.read_exact(&mut length) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error).context("Failed to read native message length"),
    }
    let length = u32::from_le_bytes(length);
    anyhow::ensure!(
        length <= MAX_MESSAGE_LEN,
        "Native message length {length} exceeds the {MAX_MESSAGE_LEN}-byte limit"
    );
    let mut buffer = vec![0u8; length as usize];
    reader
        .read_exact(&mut buffer)
        .context("Failed to read native message body")?;
    Ok(Some(buffer))
}

/// Write one length-prefixed JSON response and flush so the browser sees it.
fn write_message(writer: &mut impl Write, response: &Response) -> Result<()> {
    let payload = serde_json::to_vec(response)?;
    let length = u32::try_from(payload.len())
        .context("Response exceeds the maximum native message length")?;
    writer.write_all(&length.to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn encode(json: &str) -> Vec<u8> {
        let mut buffer = (json.len() as u32).to_le_bytes().to_vec();
        buffer.extend_from_slice(json.as_bytes());
        buffer
    }

    #[test]
    fn reads_and_decodes_a_length_prefixed_message() {
        let framed = encode(r#"{"action":"ping"}"#);
        let mut cursor = Cursor::new(framed);
        let message = read_message(&mut cursor).unwrap().unwrap();
        assert_eq!(message, br#"{"action":"ping"}"#);
        assert!(read_message(&mut cursor).unwrap().is_none());
    }

    #[test]
    fn ping_reports_version() {
        let library = Path::new("/tmp/does-not-matter");
        let response = handle(library, br#"{"action":"ping"}"#);
        let mut out = Vec::new();
        write_message(&mut out, &response).unwrap();
        let body = &out[4..];
        let value: Value = serde_json::from_slice(body).unwrap();
        assert_eq!(value["ok"], serde_json::json!(true));
        assert_eq!(value["action"], serde_json::json!("ping"));
        assert_eq!(
            value["version"],
            serde_json::json!(env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn malformed_request_becomes_an_error_response() {
        let library = Path::new("/tmp/does-not-matter");
        let response = handle(library, br#"{"action":"teleport"}"#);
        match response {
            Response::Error { ok, error } => {
                assert!(!ok);
                assert!(error.contains("teleport"), "{error}");
            }
            other => panic!("expected error response, got {other:?}"),
        }
    }

    #[test]
    fn rejects_oversized_messages() {
        let mut framed = (MAX_MESSAGE_LEN + 1).to_le_bytes().to_vec();
        framed.push(0);
        let mut cursor = Cursor::new(framed);
        assert!(read_message(&mut cursor).is_err());
    }

    fn write_reference(library: &Path, key: &str, info: &str) {
        let directory = library.join(key);
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("info.toml"), info).unwrap();
    }

    fn reply(library: &Path, request: &str) -> Value {
        let mut out = Vec::new();
        write_message(&mut out, &handle(library, request.as_bytes())).unwrap();
        serde_json::from_slice(&out[4..]).unwrap()
    }

    fn sample_library() -> tempfile::TempDir {
        let library = tempfile::tempdir().unwrap();
        write_reference(
            library.path(),
            "vaswani-2017-attention",
            "title = \"Attention Is All You Need\"\nauthors = [\"Ashish Vaswani\"]\nyear = 2017\narxiv = \"1706.03762v7\"\ntags = [\"transformers\"]\nfiles = []\n",
        );
        write_reference(
            library.path(),
            "jumper-2021-highly",
            "title = \"Highly accurate protein structure prediction with AlphaFold\"\nauthors = [\"John Jumper\"]\nyear = 2021\ndoi = \"10.1038/S41586-021-03819-2\"\njournal = \"Nature\"\ntags = [\"proteins\"]\nfiles = []\n",
        );
        write_reference(
            library.path(),
            "adrien-2024-revisiting",
            "title = \"Revisiting feature prediction\"\nauthors = [\"Bardes Adrien\"]\nyear = 2024\ndoi = \"10.48550/arXiv.2404.08471\"\ntags = [\"transformers\", \"video\"]\nfiles = []\n",
        );
        library
    }

    #[test]
    fn identifiers_come_from_ids_dois_and_urls() {
        let arxiv = |id: &str| Identifiers {
            arxiv: Some(id.to_string()),
            doi: None,
        };
        assert_eq!(Identifiers::parse("1706.03762v3"), arxiv("1706.03762"));
        assert_eq!(
            Identifiers::parse("https://arxiv.org/abs/1706.03762"),
            arxiv("1706.03762")
        );
        assert_eq!(
            Identifiers::parse("https://www.nature.com/articles/10.1038/S41586-021-03819-2?x=1"),
            Identifiers {
                arxiv: None,
                doi: Some("10.1038/s41586-021-03819-2".to_string()),
            }
        );
        assert_eq!(
            Identifiers::parse("10.48550/arXiv.2404.08471v2")
                .arxiv
                .as_deref(),
            Some("2404.08471")
        );
        assert!(Identifiers::parse("https://example.org/paper").is_empty());
        assert_eq!(unversioned("2601.05148v1"), "2601.05148");
        assert_eq!(unversioned("hep-th/9901001"), "hep-th/9901001");
    }

    #[test]
    fn lookup_finds_references_by_arxiv_id_or_doi() {
        let library = sample_library();
        let found = |input: &str| {
            let value = reply(
                library.path(),
                &serde_json::json!({ "action": "lookup", "input": input }).to_string(),
            );
            assert_eq!(value["ok"], serde_json::json!(true), "{value}");
            value["found"]["key"].as_str().map(str::to_string)
        };
        assert_eq!(
            found("1706.03762").as_deref(),
            Some("vaswani-2017-attention")
        );
        assert_eq!(
            found("10.1038/s41586-021-03819-2").as_deref(),
            Some("jumper-2021-highly")
        );
        // Stored only as an arXiv DOI, found by the bare ID.
        assert_eq!(
            found("2404.08471v1").as_deref(),
            Some("adrien-2024-revisiting")
        );
        assert_eq!(found("2501.00001"), None);
        assert_eq!(found("https://example.org/paper"), None);

        let value = reply(
            library.path(),
            r#"{"action":"lookup","input":"1706.03762"}"#,
        );
        assert_eq!(
            value["found"]["url"],
            serde_json::json!("https://arxiv.org/abs/1706.03762v7")
        );
    }

    #[test]
    fn search_matches_every_word_and_tag() {
        let library = sample_library();
        let keys = |query: &str| -> (u64, Vec<String>) {
            let value = reply(
                library.path(),
                &serde_json::json!({ "action": "search", "query": query }).to_string(),
            );
            assert_eq!(value["ok"], serde_json::json!(true), "{value}");
            let keys = value["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|hit| hit["key"].as_str().unwrap().to_string())
                .collect();
            (value["total"].as_u64().unwrap(), keys)
        };
        assert_eq!(keys("").0, 3);
        assert_eq!(keys("alphafold").1, ["jumper-2021-highly"]);
        assert_eq!(keys("ATTENTION vaswani").1, ["vaswani-2017-attention"]);
        assert_eq!(keys("attention protein").0, 0);
        let (total, mut tagged) = keys("#Transformers");
        tagged.sort();
        assert_eq!(total, 2);
        assert_eq!(tagged, ["adrien-2024-revisiting", "vaswani-2017-attention"]);
        assert_eq!(keys("#transformers video").1, ["adrien-2024-revisiting"]);
        // A title match outranks one found only in the authors.
        write_reference(
            library.path(),
            "smith-2020-other",
            "title = \"Other work\"\nauthors = [\"Ann Revisiting\"]\nfiles = []\n",
        );
        assert_eq!(keys("revisiting").1[0], "adrien-2024-revisiting");
    }

    #[test]
    fn search_respects_the_limit() {
        let library = sample_library();
        let value = reply(
            library.path(),
            r#"{"action":"search","query":"","limit":1}"#,
        );
        assert_eq!(value["total"], serde_json::json!(3));
        assert_eq!(value["results"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn lookup_by_key_with_tag_counts() {
        let library = sample_library();
        let value = reply(
            library.path(),
            r#"{"action":"lookup","key":"jumper-2021-highly","include_tags":true}"#,
        );
        assert_eq!(
            value["found"]["title"],
            serde_json::json!("Highly accurate protein structure prediction with AlphaFold")
        );
        assert_eq!(
            value["tags"],
            serde_json::json!([
                { "name": "transformers", "count": 2 },
                { "name": "proteins", "count": 1 },
                { "name": "video", "count": 1 },
            ])
        );
        // Without include_tags the reply carries no tag list.
        let value = reply(
            library.path(),
            r#"{"action":"lookup","input":"1706.03762"}"#,
        );
        assert!(value.get("tags").is_none());
        let value = reply(library.path(), r#"{"action":"lookup","key":"../x"}"#);
        assert_eq!(value["ok"], serde_json::json!(false));
    }

    #[test]
    fn update_changes_title_and_tags_and_keeps_other_edits() {
        let library = sample_library();
        // Someone adds a tag in the TUI while the popup is open.
        let directory = library.path().join("vaswani-2017-attention");
        let mut reference = crate::metadata::read_info(&directory).unwrap();
        reference.tags.push("classic".to_string());
        crate::metadata::write_info(&directory, &reference).unwrap();

        let value = reply(
            library.path(),
            r#"{"action":"update","key":"vaswani-2017-attention","title":"  Attention   is all you need ","add_tags":["NLP"," method ","nlp"],"remove_tags":["TRANSFORMERS"]}"#,
        );
        assert_eq!(value["ok"], serde_json::json!(true), "{value}");
        assert_eq!(value["changed"], serde_json::json!(["tags", "title"]));
        assert_eq!(
            value["found"]["title"],
            serde_json::json!("Attention is all you need")
        );
        assert_eq!(
            value["found"]["tags"],
            serde_json::json!(["classic", "NLP", "method"])
        );

        let stored = crate::metadata::read_info(&directory).unwrap();
        assert_eq!(stored.title, "Attention is all you need");
        assert_eq!(stored.tags, ["classic", "NLP", "method"]);
        assert_eq!(stored.arxiv.as_deref(), Some("1706.03762v7"));
        let index = crate::index::Index::open(library.path()).unwrap();
        let hits = index.search_with_limit("method", None).unwrap();
        assert!(
            hits.iter()
                .any(|hit| hit.dir_name == "vaswani-2017-attention")
        );

        // Nothing to change: nothing is written.
        let value = reply(
            library.path(),
            r#"{"action":"update","key":"vaswani-2017-attention","add_tags":["method"]}"#,
        );
        assert_eq!(value["changed"], serde_json::json!([]));

        for bad in [
            r#"{"action":"update","key":"vaswani-2017-attention","title":"   "}"#,
            r#"{"action":"update","key":"../vaswani-2017-attention","add_tags":["x"]}"#,
        ] {
            assert_eq!(
                reply(library.path(), bad)["ok"],
                serde_json::json!(false),
                "{bad}"
            );
        }
    }

    #[test]
    fn remove_moves_the_reference_to_trash() {
        let library = sample_library();
        let index = crate::index::Index::open(library.path()).unwrap();
        index.reindex(library.path()).unwrap();
        let value = reply(
            library.path(),
            r#"{"action":"remove","key":"jumper-2021-highly"}"#,
        );
        assert_eq!(value["ok"], serde_json::json!(true), "{value}");
        assert!(!library.path().join("jumper-2021-highly").exists());
        assert!(
            library
                .path()
                .join(".trash/jumper-2021-highly/info.toml")
                .is_file()
        );
        assert!(
            index
                .search_with_limit("alphafold", None)
                .unwrap()
                .is_empty()
        );
        let lookup = reply(
            library.path(),
            r#"{"action":"lookup","input":"10.1038/s41586-021-03819-2"}"#,
        );
        assert!(lookup["found"].is_null());
        let again = reply(
            library.path(),
            r#"{"action":"remove","key":"jumper-2021-highly"}"#,
        );
        assert_eq!(again["ok"], serde_json::json!(false));
    }

    #[test]
    fn open_pdf_refuses_keys_outside_the_library_and_missing_pdfs() {
        let library = sample_library();
        for key in ["../etc", "/etc", "missing-key", "vaswani-2017-attention"] {
            let value = reply(
                library.path(),
                &serde_json::json!({ "action": "open_pdf", "key": key }).to_string(),
            );
            assert_eq!(value["ok"], serde_json::json!(false), "{key}: {value}");
        }
    }

    #[test]
    fn empty_add_input_is_rejected() {
        let library = Path::new("/tmp/does-not-matter");
        let response = add(library, "   ", false);
        matches!(response, Response::Error { .. })
            .then_some(())
            .expect("blank input should error");
    }
}
