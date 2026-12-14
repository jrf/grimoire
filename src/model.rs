use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum ReferenceKind {
    #[default]
    Paper,
    Book,
    /// A paper in conference proceedings. `journal` holds the proceedings
    /// title and `publisher` the proceedings publisher.
    Conference,
    /// A dataset deposited in a repository. `publisher` holds the repository
    /// and `edition` the dataset version.
    Dataset,
}

impl ReferenceKind {
    pub fn is_paper(&self) -> bool {
        *self == Self::Paper
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reference {
    #[serde(default, skip_serializing_if = "ReferenceKind::is_paper")]
    pub kind: ReferenceKind,
    pub title: String,
    #[serde(default)]
    pub authors: Vec<String>,
    pub year: Option<u16>,
    pub doi: Option<String>,
    pub arxiv: Option<String>,
    pub journal: Option<String>,
    /// Abbreviated journal title (for example the NLM abbreviation).
    pub journal_abbrev: Option<String>,
    pub volume: Option<String>,
    pub issue: Option<String>,
    /// Page range or article number.
    pub pages: Option<String>,
    pub edition: Option<String>,
    pub publisher: Option<String>,
    pub series: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub isbn: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub files: Vec<String>,
    pub r#abstract: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::{Reference, ReferenceKind};

    #[test]
    fn legacy_metadata_defaults_to_paper() {
        let reference: Reference = toml::from_str("title = \"Synthetic work\"\n").unwrap();
        assert_eq!(reference.kind, ReferenceKind::Paper);
        assert!(reference.edition.is_none());
        assert!(reference.isbn.is_empty());
        assert!(reference.journal_abbrev.is_none());
        assert!(reference.volume.is_none());
        assert!(reference.issue.is_none());
        assert!(reference.pages.is_none());
    }

    #[test]
    fn journal_issue_metadata_round_trips() {
        let source = concat!(
            "title = \"Synthetic article\"\n",
            "authors = [\"Ada Example\"]\n",
            "year = 2026\n",
            "journal = \"Synthetic Data\"\n",
            "journal_abbrev = \"Synth Data\"\n",
            "volume = \"10\"\n",
            "issue = \"1\"\n",
            "pages = \"75\"\n",
        );
        let reference: Reference = toml::from_str(source).unwrap();
        assert_eq!(reference.kind, ReferenceKind::Paper);
        assert_eq!(reference.journal_abbrev.as_deref(), Some("Synth Data"));
        assert_eq!(reference.volume.as_deref(), Some("10"));
        assert_eq!(reference.issue.as_deref(), Some("1"));
        assert_eq!(reference.pages.as_deref(), Some("75"));
        assert_eq!(
            toml::from_str::<Reference>(&toml::to_string(&reference).unwrap()).unwrap(),
            reference
        );
    }

    #[test]
    fn conference_and_dataset_kinds_round_trip() {
        for (name, kind) in [
            ("conference", ReferenceKind::Conference),
            ("dataset", ReferenceKind::Dataset),
        ] {
            let source = format!("kind = \"{name}\"\ntitle = \"Synthetic work\"\n");
            let reference: Reference = toml::from_str(&source).unwrap();
            assert_eq!(reference.kind, kind);
            assert!(
                toml::to_string(&reference)
                    .unwrap()
                    .contains(&format!("kind = \"{name}\""))
            );
        }
    }

    #[test]
    fn book_metadata_round_trips() {
        let source = concat!(
            "kind = \"book\"\n",
            "title = \"Synthetic Analysis\"\n",
            "authors = [\"Ada Example\"]\n",
            "year = 2026\n",
            "edition = \"2\"\n",
            "publisher = \"Example Press\"\n",
            "isbn = [\"978-0-00-000000-0\"]\n",
        );
        let reference: Reference = toml::from_str(source).unwrap();
        assert_eq!(reference.kind, ReferenceKind::Book);
        assert_eq!(reference.edition.as_deref(), Some("2"));
        assert_eq!(reference.isbn, ["978-0-00-000000-0"]);
        assert_eq!(
            toml::from_str::<Reference>(&toml::to_string(&reference).unwrap()).unwrap(),
            reference
        );
    }
}
