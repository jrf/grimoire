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
    use super::{changes, citation, clean_tags, list, print_json, reference_dir, trash};
    use crate::model::{Reference, ReferenceKind};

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
