use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::metadata;
use crate::model::{Reference, ReferenceKind};
use crate::storage;

/// A reference paired with its citation key (the library directory name),
/// flattened so the key sits alongside the reference fields in the output.
#[derive(Serialize)]
struct ExportEntry {
    key: String,
    #[serde(flatten)]
    reference: Reference,
}

pub fn run(
    library: &Path,
    format: &str,
    output: Option<&Path>,
    tags: &[String],
    keys: &[String],
) -> Result<()> {
    // Named keys must all exist, so a typo is an error rather than a
    // silently shorter export.
    for key in keys {
        crate::cli::reference_dir(library, key)?;
    }
    let dirs = storage::list_ref_dirs(library)?;

    let mut entries = Vec::new();
    for dir in &dirs {
        let key = dir
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        match metadata::read_info(dir) {
            Ok(reference) => entries.push(ExportEntry { key, reference }),
            Err(e) => eprintln!("warning: skipping {}: {}", dir.display(), e),
        }
    }

    // Keep only references carrying at least one of the requested tags.
    if !tags.is_empty() {
        entries.retain(|e| e.reference.tags.iter().any(|t| tags.contains(t)));
    }
    if !keys.is_empty() {
        entries.retain(|e| keys.contains(&e.key));
    }

    let rendered = match format.to_lowercase().as_str() {
        "yaml" | "yml" => serde_norway::to_string(&entries)?,
        "json" => serde_json::to_string_pretty(&entries)?,
        "bibtex" | "bib" => entries
            .iter()
            .map(|e| to_bibtex(&e.key, &e.reference))
            .collect::<Vec<_>>()
            .join("\n\n"),
        "hayagriva" => {
            let library: BTreeMap<String, HayagrivaEntry> = entries
                .iter()
                .map(|e| (e.key.clone(), to_hayagriva(&e.reference)))
                .collect();
            serde_norway::to_string(&library)?
        }
        other => anyhow::bail!(
            "Unknown export format: {other} (expected yaml, json, bibtex, or hayagriva)"
        ),
    };

    match output {
        Some(path) => {
            std::fs::write(path, format!("{rendered}\n"))
                .with_context(|| format!("Failed to write {}", path.display()))?;
            eprintln!(
                "Exported {} reference(s) → {}",
                entries.len(),
                path.display()
            );
        }
        None => println!("{rendered}"),
    }
    Ok(())
}

/// Normalize an author name to `Family, Given` order so citation processors
/// (Hayagriva, BibTeX) can identify the surname. A name that already contains a
/// comma is assumed to be in `Family, Given` order and is left as-is, aside from
/// trimming stray trailing commas/whitespace. Single-token names are returned
/// unchanged.
fn family_given(author: &str) -> String {
    let author = author.trim();
    if author.contains(',') {
        return author.trim_end_matches(',').trim().to_string();
    }
    let tokens: Vec<&str> = author.split_whitespace().collect();
    match tokens.split_last() {
        Some((surname, given)) if !given.is_empty() => format!("{surname}, {}", given.join(" ")),
        _ => author.to_string(),
    }
}

/// Render a single reference as a BibTeX entry.
pub fn to_bibtex(cite_key: &str, r: &Reference) -> String {
    let entry_type = match r.kind {
        ReferenceKind::Paper => "article",
        ReferenceKind::Book => "book",
        ReferenceKind::Conference => "inproceedings",
        ReferenceKind::Dataset => "misc",
    };
    let mut bib = format!("@{entry_type}{{{cite_key},\n");
    bib.push_str(&format!("  title = {{{}}},\n", r.title));
    let authors = r
        .authors
        .iter()
        .map(|a| family_given(a))
        .collect::<Vec<_>>()
        .join(" and ");
    if !authors.is_empty() {
        bib.push_str(&format!("  author = {{{authors}}},\n"));
    }
    if let Some(year) = r.year {
        bib.push_str(&format!("  year = {{{year}}},\n"));
    }
    if let Some(ref journal) = r.journal {
        let field = match r.kind {
            ReferenceKind::Conference => "booktitle",
            _ => "journal",
        };
        bib.push_str(&format!("  {field} = {{{journal}}},\n"));
    }
    if let Some(ref volume) = r.volume {
        bib.push_str(&format!("  volume = {{{volume}}},\n"));
    }
    if let Some(ref issue) = r.issue {
        bib.push_str(&format!("  number = {{{issue}}},\n"));
    }
    if let Some(ref pages) = r.pages {
        bib.push_str(&format!("  pages = {{{pages}}},\n"));
    }
    if let Some(ref publisher) = r.publisher {
        bib.push_str(&format!("  publisher = {{{publisher}}},\n"));
    }
    if let Some(ref edition) = r.edition {
        bib.push_str(&format!("  edition = {{{edition}}},\n"));
    }
    if let Some(ref series) = r.series {
        bib.push_str(&format!("  series = {{{series}}},\n"));
    }
    if !r.isbn.is_empty() {
        bib.push_str(&format!("  isbn = {{{}}},\n", r.isbn.join(", ")));
    }
    if let Some(ref doi) = r.doi {
        bib.push_str(&format!("  doi = {{{doi}}},\n"));
    }
    if let Some(ref arxiv) = r.arxiv {
        bib.push_str(&format!("  eprint = {{{arxiv}}},\n"));
        bib.push_str("  archiveprefix = {arXiv},\n");
    }
    bib.push('}');
    bib
}

/// A single entry in a Hayagriva bibliography (Typst's YAML citation format).
/// The library is a mapping of citation key -> entry.
#[derive(Serialize)]
struct HayagrivaEntry {
    #[serde(rename = "type")]
    entry_type: String,
    title: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    author: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    date: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<HayagrivaParent>,
    /// Page range or article number within the parent.
    #[serde(rename = "page-range", skip_serializing_if = "Option::is_none")]
    page_range: Option<String>,
    /// Repository holding a dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    publisher: Option<String>,
    /// Dataset version.
    #[serde(skip_serializing_if = "Option::is_none")]
    edition: Option<String>,
    #[serde(rename = "serial-number", skip_serializing_if = "Option::is_none")]
    serial_number: Option<HayagrivaSerial>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(rename = "abstract", skip_serializing_if = "Option::is_none")]
    r#abstract: Option<String>,
}

/// The containing work (e.g. the journal or proceedings a paper appears in).
#[derive(Serialize)]
struct HayagrivaParent {
    #[serde(rename = "type")]
    entry_type: String,
    title: HayagrivaTitle,
    #[serde(skip_serializing_if = "Option::is_none")]
    volume: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    issue: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    publisher: Option<String>,
}

/// A title, optionally with the abbreviated form citation styles use for
/// journal names.
#[derive(Serialize)]
#[serde(untagged)]
enum HayagrivaTitle {
    Plain(String),
    WithShort { value: String, short: String },
}

/// Identifiers Hayagriva groups under `serial-number`.
#[derive(Serialize)]
struct HayagrivaSerial {
    #[serde(skip_serializing_if = "Option::is_none")]
    doi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    arxiv: Option<String>,
}

fn to_hayagriva(r: &Reference) -> HayagrivaEntry {
    let serial = if r.doi.is_some() || r.arxiv.is_some() {
        Some(HayagrivaSerial {
            doi: r.doi.clone(),
            arxiv: r.arxiv.clone(),
        })
    } else {
        None
    };

    let is_conference = r.kind == ReferenceKind::Conference;
    let is_dataset = r.kind == ReferenceKind::Dataset;

    HayagrivaEntry {
        entry_type: match r.kind {
            ReferenceKind::Paper | ReferenceKind::Conference => "article",
            ReferenceKind::Book => "book",
            ReferenceKind::Dataset => "repository",
        }
        .to_string(),
        title: r.title.clone(),
        author: r.authors.iter().map(|a| family_given(a)).collect(),
        date: r.year,
        // A journal article sits in a periodical (with volume and issue); a
        // conference paper sits in proceedings (with their publisher).
        parent: r.journal.clone().map(|title| HayagrivaParent {
            entry_type: if is_conference {
                "proceedings"
            } else {
                "periodical"
            }
            .to_string(),
            title: match r.journal_abbrev.clone() {
                Some(short) => HayagrivaTitle::WithShort {
                    value: title,
                    short,
                },
                None => HayagrivaTitle::Plain(title),
            },
            volume: r.volume.clone(),
            issue: r.issue.clone(),
            publisher: r.publisher.clone().filter(|_| is_conference),
        }),
        page_range: r.pages.clone(),
        publisher: r.publisher.clone().filter(|_| is_dataset),
        edition: r.edition.clone().filter(|_| is_dataset),
        serial_number: serial,
        // Hayagriva's Chicago styles link DOI serial numbers, but do not render
        // arXiv serial numbers as links. Give arXiv-only works an explicit URL.
        url: r
            .arxiv
            .as_ref()
            .filter(|_| r.doi.is_none())
            .map(|id| format!("https://arxiv.org/abs/{id}")),
        r#abstract: r.r#abstract.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{to_bibtex, to_hayagriva};
    use crate::model::Reference;

    #[test]
    fn exports_only_the_named_keys_and_rejects_unknown_ones() {
        let library = tempfile::tempdir().unwrap();
        for key in ["alpha-2026-one", "beta-2026-two"] {
            let directory = library.path().join(key);
            std::fs::create_dir(&directory).unwrap();
            std::fs::write(directory.join("info.toml"), format!("title = \"{key}\"\n")).unwrap();
        }
        let output = library.path().join("out.bib");
        let keys = ["beta-2026-two".to_string()];
        super::run(library.path(), "bibtex", Some(&output), &[], &keys).unwrap();
        let bib = std::fs::read_to_string(&output).unwrap();
        assert!(
            bib.contains("{beta-2026-two,") && !bib.contains("alpha-2026-one"),
            "{bib}"
        );
        let typo = ["beta-2026-tw".to_string()];
        assert!(super::run(library.path(), "bibtex", Some(&output), &[], &typo).is_err());
    }

    #[test]
    fn exports_books_as_bibtex_books() {
        let reference: Reference = toml::from_str(
            r#"
            kind = "book"
            title = "Synthetic Analysis"
            authors = ["Ada Example"]
            year = 2026
            edition = "2"
            publisher = "Example Press"
            series = "Synthetic Mathematics"
            isbn = ["978-0-00-000000-0"]
            "#,
        )
        .unwrap();

        let bibtex = to_bibtex("example-2026-synthetic", &reference);
        assert!(bibtex.starts_with("@book{example-2026-synthetic,"));
        assert!(bibtex.contains("publisher = {Example Press}"));
        assert!(bibtex.contains("edition = {2}"));
        assert!(bibtex.contains("isbn = {978-0-00-000000-0}"));
    }

    #[test]
    fn exports_arxiv_only_hayagriva_entries_with_links() {
        let reference: Reference = toml::from_str(
            r#"
            title = "Synthetic preprint"
            authors = ["Ada Example"]
            year = 2026
            arxiv = "2601.01234v2"
            "#,
        )
        .unwrap();

        let yaml = serde_norway::to_string(&to_hayagriva(&reference)).unwrap();
        assert!(yaml.contains("url: https://arxiv.org/abs/2601.01234v2"));
    }

    fn hayagriva(source: &str) -> serde_norway::Value {
        let reference: Reference = toml::from_str(source).unwrap();
        serde_norway::to_value(to_hayagriva(&reference)).unwrap()
    }

    fn yaml(source: &str) -> serde_norway::Value {
        serde_norway::from_str(source).unwrap()
    }

    /// An entry with only a journal name must export exactly as it did before
    /// volume, issue, and page fields existed.
    #[test]
    fn journal_only_articles_export_a_bare_periodical() {
        let exported = hayagriva(
            r#"
            title = "Synthetic article"
            authors = ["Ada Example"]
            year = 2026
            journal = "Synthetic Data"
            doi = "10.0000/synthetic"
            "#,
        );
        assert_eq!(
            exported,
            yaml(concat!(
                "type: article\n",
                "title: Synthetic article\n",
                "author: ['Example, Ada']\n",
                "date: 2026\n",
                "parent: {type: periodical, title: Synthetic Data}\n",
                "serial-number: {doi: 10.0000/synthetic}\n",
            ))
        );
    }

    #[test]
    fn exports_volume_issue_pages_and_abbreviated_journal() {
        let exported = hayagriva(
            r#"
            title = "Synthetic article"
            authors = ["Ada Example"]
            year = 2026
            journal = "Synthetic Data"
            journal_abbrev = "Synth Data"
            volume = "10"
            issue = "1"
            pages = "75"
            "#,
        );
        assert_eq!(
            exported,
            yaml(concat!(
                "type: article\n",
                "title: Synthetic article\n",
                "author: ['Example, Ada']\n",
                "date: 2026\n",
                "parent:\n",
                "  type: periodical\n",
                "  title: {value: Synthetic Data, short: Synth Data}\n",
                "  volume: '10'\n",
                "  issue: '1'\n",
                "page-range: '75'\n",
            ))
        );
    }

    #[test]
    fn exports_conference_papers_inside_proceedings() {
        let exported = hayagriva(
            r#"
            kind = "conference"
            title = "Synthetic conference paper"
            authors = ["Ada Example"]
            year = 2026
            journal = "Synthetic Computing – SYNTH 2026"
            pages = "569–578"
            publisher = "Example Press"
            "#,
        );
        assert_eq!(
            exported,
            yaml(concat!(
                "type: article\n",
                "title: Synthetic conference paper\n",
                "author: ['Example, Ada']\n",
                "date: 2026\n",
                "parent:\n",
                "  type: proceedings\n",
                "  title: Synthetic Computing – SYNTH 2026\n",
                "  publisher: Example Press\n",
                "page-range: 569–578\n",
            ))
        );
    }

    #[test]
    fn exports_datasets_as_repository_entries() {
        let exported = hayagriva(
            r#"
            kind = "dataset"
            title = "Synthetic dataset"
            authors = ["Vera Example, Ada"]
            year = 2026
            doi = "10.0000/synthetic.data"
            edition = "3.1"
            publisher = "Example Repository"
            "#,
        );
        assert_eq!(
            exported,
            yaml(concat!(
                "type: repository\n",
                "title: Synthetic dataset\n",
                "author: ['Vera Example, Ada']\n",
                "date: 2026\n",
                "publisher: Example Repository\n",
                "edition: '3.1'\n",
                "serial-number: {doi: 10.0000/synthetic.data}\n",
            ))
        );
    }

    #[test]
    fn exports_conference_and_dataset_bibtex_types() {
        let conference: Reference = toml::from_str(
            r#"
            kind = "conference"
            title = "Synthetic conference paper"
            journal = "SYNTH 2026"
            volume = "4"
            issue = "2"
            pages = "1-9"
            "#,
        )
        .unwrap();
        let bibtex = to_bibtex("example-2026-synthetic", &conference);
        assert!(bibtex.starts_with("@inproceedings{example-2026-synthetic,"));
        assert!(bibtex.contains("booktitle = {SYNTH 2026}"));
        assert!(bibtex.contains("volume = {4}"));
        assert!(bibtex.contains("number = {2}"));
        assert!(bibtex.contains("pages = {1-9}"));

        let dataset: Reference =
            toml::from_str("kind = \"dataset\"\ntitle = \"Synthetic dataset\"\n").unwrap();
        assert!(to_bibtex("example-2026-data", &dataset).starts_with("@misc{example-2026-data,"));
    }
}
