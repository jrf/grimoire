use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::metadata;
use crate::model::Reference;
use crate::storage;

#[derive(Debug, Serialize)]
pub struct ReferenceRecord {
    pub key: String,
    pub directory: PathBuf,
    pub pdf: Option<PathBuf>,
    #[serde(flatten)]
    pub reference: Reference,
}

#[derive(Debug, Serialize)]
pub struct FieldChange {
    pub field: String,
    pub before: serde_json::Value,
    pub after: serde_json::Value,
}

#[derive(Debug, Serialize)]
pub struct MutationRecord {
    pub key: String,
    pub changed: bool,
    pub applied: bool,
    pub changes: Vec<FieldChange>,
    pub reference: Reference,
}

#[derive(Serialize)]
struct Response<T> {
    ok: bool,
    data: T,
    warnings: Vec<String>,
    errors: Vec<String>,
}

pub fn print_json<T: Serialize>(data: T) -> Result<()> {
    print_json_with_warnings(data, Vec::new())
}

pub fn print_json_with_warnings<T: Serialize>(data: T, warnings: Vec<String>) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&Response {
            ok: true,
            data,
            warnings,
            errors: Vec::new(),
        })?
    );
    Ok(())
}

pub fn print_json_error(error: &anyhow::Error) {
    let response = serde_json::json!({
        "ok": false,
        "data": null,
        "warnings": [],
        "errors": [format!("{error:#}")],
    });
    println!("{}", serde_json::to_string_pretty(&response).unwrap());
}

pub fn records(library: &Path) -> Result<(Vec<ReferenceRecord>, Vec<String>)> {
    let mut records = Vec::new();
    let mut warnings = Vec::new();
    for directory in storage::list_ref_dirs(library)? {
        let key = directory
            .file_name()
            .context("Reference directory has no name")?
            .to_string_lossy()
            .to_string();
        let reference = match metadata::read_info(&directory) {
            Ok(reference) => reference,
            Err(error) => {
                warnings.push(format!("Skipping {key}: {error:#}"));
                continue;
            }
        };
        let pdf = find_pdf(&directory, &reference);
        records.push(ReferenceRecord {
            key,
            directory,
            pdf,
            reference,
        });
    }
    Ok((records, warnings))
}

/// The lowercased text `list` (and the browser search) match a query against.
pub fn searchable_text(record: &ReferenceRecord) -> String {
    format!(
        "{} {} {} {} {} {} {} {} {} {}",
        record.key,
        record.reference.title,
        record.reference.authors.join(" "),
        record.reference.tags.join(" "),
        record.reference.doi.as_deref().unwrap_or_default(),
        record.reference.arxiv.as_deref().unwrap_or_default(),
        record.reference.publisher.as_deref().unwrap_or_default(),
        record.reference.series.as_deref().unwrap_or_default(),
        record.reference.edition.as_deref().unwrap_or_default(),
        record.reference.isbn.join(" "),
    )
    .to_lowercase()
}

pub fn list(
    library: &Path,
    query: Option<&str>,
    tags: &[String],
    limit: Option<usize>,
) -> Result<(Vec<ReferenceRecord>, Vec<String>)> {
    let query = query.map(str::trim).filter(|query| !query.is_empty());
    let (mut records, warnings) = records(library)?;
    records.retain(|record| {
        let matches_query =
            query.is_none_or(|query| searchable_text(record).contains(&query.to_lowercase()));
        let matches_tag = tags.is_empty()
            || record
                .reference
                .tags
                .iter()
                .any(|tag| tags.iter().any(|wanted| tag.eq_ignore_ascii_case(wanted)));
        matches_query && matches_tag
    });
    if let Some(limit) = limit {
        records.truncate(limit);
    }
    Ok((records, warnings))
}

pub fn show(library: &Path, key: &str) -> Result<ReferenceRecord> {
    let directory = reference_dir(library, key)?;
    let reference = metadata::read_info(&directory)?;
    let pdf = find_pdf(&directory, &reference);
    Ok(ReferenceRecord {
        key: key.to_string(),
        directory,
        pdf,
        reference,
    })
}

/// The identifiers a lookup can match on. arXiv versions are dropped, so
/// `1706.03762v7` finds `1706.03762`; DOIs compare case-insensitively.
#[derive(Debug, Default, PartialEq)]
pub struct Identifiers {
    pub arxiv: Option<String>,
    pub doi: Option<String>,
}

impl Identifiers {
    pub fn parse(input: &str) -> Self {
        let input = input.trim();
        // How papers cite arXiv: "arXiv:1706.03762".
        let bare = input
            .get(..6)
            .filter(|prefix| prefix.eq_ignore_ascii_case("arxiv:"))
            .map_or(input, |_| input[6..].trim());
        if let Some(id) = crate::fetch::detect_arxiv_id(bare) {
            return Identifiers {
                arxiv: Some(unversioned(&id).to_string()),
                doi: None,
            };
        }
        // Publisher URLs put the DOI in the path; drop what follows it.
        let doi = crate::fetch::detect_doi(input).map(|doi| {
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

    pub fn is_empty(&self) -> bool {
        self.arxiv.is_none() && self.doi.is_none()
    }

    pub fn matches(&self, reference: &Reference) -> bool {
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

pub fn unversioned(arxiv_id: &str) -> &str {
    match arxiv_id.rsplit_once('v') {
        Some((id, version))
            if !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit()) =>
        {
            id
        }
        _ => arxiv_id,
    }
}

/// Each record reduced to the named fields (`key`, `title`, `year`, …, the
/// same names as the full `--json` output). Unknown names are an error that
/// lists the valid ones.
pub fn select_fields(
    records: &[ReferenceRecord],
    fields: &[String],
) -> Result<Vec<serde_json::Map<String, serde_json::Value>>> {
    let mut rows = Vec::with_capacity(records.len());
    for record in records {
        let serde_json::Value::Object(mut all) = serde_json::to_value(record)? else {
            anyhow::bail!("Reference did not serialize as an object");
        };
        let mut row = serde_json::Map::new();
        for field in fields {
            let field = field.trim();
            anyhow::ensure!(
                RECORD_FIELDS.contains(&field),
                "Unknown field {field:?}; expected one of: {}",
                RECORD_FIELDS.join(", ")
            );
            // Fields at their default (an empty `isbn`, `kind = paper`) are
            // left out when serialized; report them as such.
            let value = all.remove(field).unwrap_or_else(|| match field {
                "kind" => serde_json::Value::from("paper"),
                "isbn" => serde_json::Value::Array(Vec::new()),
                _ => serde_json::Value::Null,
            });
            row.insert(field.to_string(), value);
        }
        rows.push(row);
    }
    Ok(rows)
}

/// The fields of a `list --json` / `show --json` entry.
pub const RECORD_FIELDS: &[&str] = &[
    "key",
    "directory",
    "pdf",
    "kind",
    "title",
    "authors",
    "year",
    "doi",
    "arxiv",
    "journal",
    "journal_abbrev",
    "volume",
    "issue",
    "pages",
    "edition",
    "publisher",
    "series",
    "isbn",
    "tags",
    "files",
    "abstract",
];

/// A JSON value as one tab-separated column: lists joined with "; ",
/// missing values empty, tabs and newlines flattened to spaces.
pub fn plain_value(value: &serde_json::Value) -> String {
    let text = match value {
        serde_json::Value::Null => String::new(),
        serde_json::Value::String(text) => text.clone(),
        serde_json::Value::Array(items) => {
            items.iter().map(plain_value).collect::<Vec<_>>().join("; ")
        }
        other => other.to_string(),
    };
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Find the reference with this arXiv ID or DOI, in any form `add` accepts:
/// a bare ID, `arXiv:…`, a versioned ID, an arxiv.org / doi.org / publisher
/// URL. Errors if the input names neither.
pub fn lookup(library: &Path, input: &str) -> Result<Option<ReferenceRecord>> {
    let identifiers = Identifiers::parse(input);
    anyhow::ensure!(
        !identifiers.is_empty(),
        "No arXiv ID or DOI found in {input:?}"
    );
    let (records, _warnings) = records(library)?;
    Ok(records
        .into_iter()
        .find(|record| identifiers.matches(&record.reference)))
}

/// Where a reference's full text came from.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TextSource {
    /// Docling's Markdown (`derived/<name>/document.md`): headings, tables
    /// and reading order preserved.
    Docling,
    /// Text pulled from the PDF itself. Rougher: no headings, and columns
    /// or tables may run together.
    Pdf,
}

#[derive(Debug, Serialize)]
pub struct FullText {
    pub key: String,
    pub source: TextSource,
    pub path: PathBuf,
    /// Characters in the whole document.
    pub chars: usize,
    /// Whether `text` was cut short by `max_chars`.
    pub truncated: bool,
    pub text: String,
}

/// A reference's full text: Docling's Markdown when the paper has been
/// converted, otherwise the PDF's text. `max_chars` keeps the start.
pub fn full_text(library: &Path, key: &str, max_chars: Option<usize>) -> Result<FullText> {
    let record = show(library, key)?;
    let (source, path, text) = match docling_markdown(&record.directory) {
        Some(path) => {
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("Failed to read {}", path.display()))?;
            (TextSource::Docling, path, text)
        }
        None => {
            let pdf = record
                .pdf
                .with_context(|| format!("{key} has no PDF and no Docling conversion"))?;
            let text = metadata::extract_pdf_text(&pdf)
                .with_context(|| format!("No text could be extracted from {}", pdf.display()))?;
            (TextSource::Pdf, pdf, text)
        }
    };
    let chars = text.chars().count();
    let (text, truncated) = match max_chars {
        Some(limit) if limit < chars => (text.chars().take(limit).collect(), true),
        _ => (text, false),
    };
    Ok(FullText {
        key: key.to_string(),
        source,
        path,
        chars,
        truncated,
        text,
    })
}

/// The newest `derived/*/document.md` (a paper converted twice keeps both
/// bundles; the later one is the one to read).
fn docling_markdown(directory: &Path) -> Option<PathBuf> {
    std::fs::read_dir(directory.join("derived"))
        .ok()?
        .flatten()
        .map(|entry| entry.path().join("document.md"))
        .filter(|path| path.is_file())
        .max_by_key(|path| {
            std::fs::metadata(path)
                .and_then(|metadata| metadata.modified())
                .ok()
        })
}

/// A reference moved to the library's `.trash` directory.
#[derive(Debug, Serialize)]
pub struct TrashedReference {
    pub key: String,
    pub title: String,
    pub trash_path: PathBuf,
}

/// Move a reference to `<library>/.trash` (as `grimoire dedup` does) and drop
/// it from the search index. Nothing is deleted: moving the directory back
/// restores it.
pub fn trash(library: &Path, key: &str) -> Result<TrashedReference> {
    let directory = reference_dir(library, key)?;
    let title = metadata::read_info(&directory)
        .map(|reference| reference.title)
        .unwrap_or_default();
    let trash_dir = library.join(".trash");
    std::fs::create_dir_all(&trash_dir)?;
    let destination = crate::dedup::unique_trash_path(&trash_dir, key);
    std::fs::rename(&directory, &destination)
        .with_context(|| format!("Failed to move {key} to {}", destination.display()))?;
    crate::index::Index::open(library)?.remove(key)?;
    Ok(TrashedReference {
        key: key.to_string(),
        title,
        trash_path: destination,
    })
}

/// Trim tags, drop empty ones, and drop repeats (compared case-insensitively,
/// as `update --add-tag` does), keeping the first spelling and the order.
pub fn clean_tags(tags: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut cleaned: Vec<String> = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if !tag.is_empty() && !cleaned.iter().any(|kept| kept.eq_ignore_ascii_case(tag)) {
            cleaned.push(tag.to_string());
        }
    }
    cleaned
}

/// Every tag in the library with how many references carry it, most used
/// first. Spellings differing only in case count as one tag.
pub fn tag_counts(records: &[ReferenceRecord]) -> Vec<(String, usize)> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for record in records {
        for tag in clean_tags(record.reference.tags.iter().cloned()) {
            match counts
                .iter_mut()
                .find(|(name, _)| name.eq_ignore_ascii_case(&tag))
            {
                Some((_, count)) => *count += 1,
                None => counts.push((tag, 1)),
            }
        }
    }
    counts.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))
    });
    counts
}

pub fn reference_dir(library: &Path, key: &str) -> Result<PathBuf> {
    anyhow::ensure!(
        !key.is_empty()
            && !Path::new(key).is_absolute()
            && Path::new(key).components().count() == 1,
        "Reference key must be one library directory name"
    );
    let directory = library.join(key);
    anyhow::ensure!(
        directory.is_dir() && directory.join("info.toml").is_file(),
        "Reference not found: {key}"
    );
    Ok(directory)
}

pub fn find_pdf(directory: &Path, reference: &Reference) -> Option<PathBuf> {
    if let Some(file) = reference.files.first() {
        let path = directory.join(file);
        if path.is_file() {
            return Some(path);
        }
    }
    std::fs::read_dir(directory)
        .ok()?
        .flatten()
        .find_map(|entry| {
            let path = entry.path();
            path.is_file().then_some(path).filter(|path| {
                path.extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
            })
        })
}

pub fn citation(key: &str, format: &str) -> Result<String> {
    match format {
        "plain" => Ok(key.to_string()),
        "latex" => Ok(format!("\\cite{{{key}}}")),
        "typst" => Ok(format!("@{key}")),
        _ => anyhow::bail!("Unknown citation format: {format} (expected plain, latex, or typst)"),
    }
}

pub fn changes(before: &Reference, after: &Reference) -> Result<Vec<FieldChange>> {
    let before = serde_json::to_value(before)?;
    let after = serde_json::to_value(after)?;
    let before = before
        .as_object()
        .context("Reference did not serialize as an object")?;
    let after = after
        .as_object()
        .context("Reference did not serialize as an object")?;
    // Fields at their default (`kind = paper`, an empty `isbn`) are omitted
    // when serialized, so walk the fields of both sides: a field present on
    // only one side has changed.
    let mut fields: Vec<&String> = before.keys().chain(after.keys()).collect();
    fields.sort();
    fields.dedup();
    let null = serde_json::Value::Null;
    Ok(fields
        .into_iter()
        .filter_map(|field| {
            let value = before.get(field).unwrap_or(&null);
            let next = after.get(field).unwrap_or(&null);
            (value != next).then(|| FieldChange {
                field: field.clone(),
                before: value.clone(),
                after: next.clone(),
            })
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{
        Identifiers, changes, citation, clean_tags, full_text, list, lookup, print_json,
        reference_dir, select_fields, trash, unversioned,
    };
    use crate::model::{Reference, ReferenceKind};

    #[test]
    fn identifiers_come_from_ids_dois_and_urls() {
        let arxiv = |id: &str| Identifiers {
            arxiv: Some(id.to_string()),
            doi: None,
        };
        assert_eq!(Identifiers::parse("1706.03762v3"), arxiv("1706.03762"));
        assert_eq!(
            Identifiers::parse("arXiv:1706.03762v3"),
            arxiv("1706.03762")
        );
        assert_eq!(Identifiers::parse("ARXIV: 1706.03762"), arxiv("1706.03762"));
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
    fn changes_report_fields_omitted_at_their_default() {
        let before: Reference = toml::from_str("title = \"Synthetic work\"\n").unwrap();
        assert!(changes(&before, &before).unwrap().is_empty());

        let mut after = before.clone();
        after.kind = ReferenceKind::Dataset;
        after.volume = Some("10".into());
        let fields = changes(&before, &after)
            .unwrap()
            .into_iter()
            .map(|change| change.field)
            .collect::<Vec<_>>();
        assert_eq!(fields, ["kind", "volume"]);

        // ...and in the other direction, back to the default.
        let fields = changes(&after, &before)
            .unwrap()
            .into_iter()
            .map(|change| change.field)
            .collect::<Vec<_>>();
        assert_eq!(fields, ["kind", "volume"]);
    }

    #[test]
    fn citation_formats_are_noninteractive() {
        assert_eq!(
            citation("synthetic-2026-paper", "plain").unwrap(),
            "synthetic-2026-paper"
        );
        assert_eq!(
            citation("synthetic-2026-paper", "latex").unwrap(),
            "\\cite{synthetic-2026-paper}"
        );
        assert_eq!(
            citation("synthetic-2026-paper", "typst").unwrap(),
            "@synthetic-2026-paper"
        );
        assert!(citation("synthetic-2026-paper", "unknown").is_err());
    }

    fn library_with(entries: &[(&str, &str)]) -> tempfile::TempDir {
        let library = tempfile::tempdir().unwrap();
        for (key, info) in entries {
            let directory = library.path().join(key);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("info.toml"), info).unwrap();
        }
        library
    }

    #[test]
    fn lookup_finds_a_reference_by_any_form_of_its_id() {
        let library = library_with(&[
            (
                "vaswani-2017-attention",
                "title = \"Attention\"\narxiv = \"1706.03762v7\"\n",
            ),
            (
                "jumper-2021-highly",
                "title = \"AlphaFold\"\ndoi = \"10.1038/S41586-021-03819-2\"\n",
            ),
        ]);
        let key = |input: &str| {
            lookup(library.path(), input)
                .unwrap()
                .map(|record| record.key)
        };
        for input in [
            "1706.03762",
            "arXiv:1706.03762v2",
            "https://arxiv.org/abs/1706.03762v1",
            "https://arxiv.org/pdf/1706.03762",
        ] {
            assert_eq!(
                key(input).as_deref(),
                Some("vaswani-2017-attention"),
                "{input}"
            );
        }
        assert_eq!(
            key("https://doi.org/10.1038/s41586-021-03819-2").as_deref(),
            Some("jumper-2021-highly")
        );
        assert_eq!(key("2301.00001"), None);
        assert!(lookup(library.path(), "attention is all you need").is_err());
    }

    #[test]
    fn select_fields_keeps_only_the_named_fields() {
        let library = library_with(&[
            (
                "synthetic-2026-book",
                "kind = \"book\"\ntitle = \"Synthetic\"\nyear = 2026\ntags = [\"a\", \"b\"]\n",
            ),
            ("synthetic-2026-paper", "title = \"Paper\"\n"),
        ]);
        let (records, _) = list(library.path(), None, &[], None).unwrap();
        let fields = ["key", "kind", "isbn", "tags"].map(String::from);
        let rows = select_fields(&records, &fields).unwrap();
        assert_eq!(
            serde_json::to_value(&rows).unwrap(),
            serde_json::json!([
                { "key": "synthetic-2026-book", "kind": "book", "isbn": [], "tags": ["a", "b"] },
                // Fields omitted at their default still come back, with it.
                { "key": "synthetic-2026-paper", "kind": "paper", "isbn": [], "tags": [] },
            ])
        );
        assert_eq!(super::plain_value(&rows[0]["tags"]), "a; b");
        let error = select_fields(&records, &["titel".to_string()]).unwrap_err();
        assert!(
            error.to_string().contains("expected one of: key,"),
            "{error}"
        );
    }

    #[test]
    fn full_text_prefers_the_newest_docling_markdown_and_truncates() {
        let library = library_with(&[("synthetic-2026-paper", "title = \"Paper\"\nfiles = []\n")]);
        let directory = library.path().join("synthetic-2026-paper");
        assert!(full_text(library.path(), "synthetic-2026-paper", None).is_err());

        for (bundle, text) in [("old", "# Old"), ("new", "# Méthode\nBody")] {
            std::fs::create_dir_all(directory.join("derived").join(bundle)).unwrap();
            std::fs::write(
                directory.join("derived").join(bundle).join("document.md"),
                text,
            )
            .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let text = full_text(library.path(), "synthetic-2026-paper", None).unwrap();
        assert_eq!(text.source, super::TextSource::Docling);
        assert_eq!(
            (text.text.as_str(), text.chars, text.truncated),
            ("# Méthode\nBody", 14, false)
        );
        // Counted in characters, so a multi-byte letter is not split.
        let text = full_text(library.path(), "synthetic-2026-paper", Some(5)).unwrap();
        assert_eq!((text.text.as_str(), text.truncated), ("# Mét", true));
        assert!(full_text(library.path(), "../synthetic-2026-paper", None).is_err());
    }

    #[test]
    fn trash_moves_the_directory_and_keeps_earlier_copies() {
        let library = tempfile::tempdir().unwrap();
        for _ in 0..2 {
            let paper = library.path().join("synthetic-2026-paper");
            std::fs::create_dir(&paper).unwrap();
            std::fs::write(
                paper.join("info.toml"),
                "title = \"Synthetic\"\nfiles = []\n",
            )
            .unwrap();
            let trashed = trash(library.path(), "synthetic-2026-paper").unwrap();
            assert_eq!(trashed.title, "Synthetic");
            assert!(!paper.exists());
            assert!(trashed.trash_path.join("info.toml").is_file());
        }
        // The second copy did not overwrite the first.
        assert!(library.path().join(".trash/synthetic-2026-paper").is_dir());
        assert!(
            library
                .path()
                .join(".trash/synthetic-2026-paper-1")
                .is_dir()
        );
        assert!(trash(library.path(), "synthetic-2026-paper").is_err());
        assert!(trash(library.path(), "../outside").is_err());
        assert!(trash(library.path(), ".trash").is_err());
    }

    #[test]
    fn tags_are_trimmed_and_deduplicated_ignoring_case() {
        let tags = ["  DINO ", "dino", "", "method", "Method", "video"].map(String::from);
        assert_eq!(clean_tags(tags), ["DINO", "method", "video"]);
    }

    #[test]
    fn reference_keys_cannot_escape_the_library() {
        let library = tempfile::tempdir().unwrap();
        assert!(reference_dir(library.path(), "../outside").is_err());
        assert!(reference_dir(library.path(), "/outside").is_err());
    }

    #[test]
    fn list_filters_synthetic_references_deterministically() {
        let library = tempfile::tempdir().unwrap();
        let paper = library.path().join("synthetic-2026-paper");
        std::fs::create_dir(&paper).unwrap();
        std::fs::write(
            paper.join("info.toml"),
            "title = \"Synthetic Retrieval Paper\"\nauthors = [\"Example, Alice\"]\nyear = 2026\ntags = [\"retrieval\"]\nfiles = []\n",
        )
        .unwrap();

        let (records, warnings) = list(
            library.path(),
            Some("synthetic"),
            &["retrieval".to_string()],
            None,
        )
        .unwrap();
        assert!(warnings.is_empty());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].key, "synthetic-2026-paper");
    }

    #[test]
    fn json_response_serializes() {
        print_json(serde_json::json!({"synthetic": true})).unwrap();
    }
}
