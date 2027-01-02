//! Namespace-aware views over structured content. Never evaluate embedded data.
use super::*;
use crate::package::patch;

pub struct ContentControl<'a> {
    pub properties: Option<WordNode<'a>>,
    pub content: WordNode<'a>,
}
pub struct Ruby<'a> {
    pub base: WordNode<'a>,
    pub annotation: WordNode<'a>,
}
impl<'a> WordNode<'a> {
    pub fn namespace(self) -> Option<&'a str> {
        self.0.tag_name().namespace()
    }
    pub fn descendants(self) -> impl Iterator<Item = Self> + 'a {
        self.0
            .descendants()
            .skip(1)
            .filter(|n| n.is_element())
            .map(Self)
    }
    pub fn is_math(self) -> bool {
        matches!(
            self.namespace(),
            Some(
                "http://schemas.openxmlformats.org/officeDocument/2006/math"
                    | "http://purl.oclc.org/ooxml/officeDocument/math"
            )
        )
    }
    pub fn is_compatibility(self) -> bool {
        self.namespace() == Some("http://schemas.openxmlformats.org/markup-compatibility/2006")
    }
    pub fn content_control(self) -> Option<ContentControl<'a>> {
        if !self.is_word() || self.name() != "sdt" {
            return None;
        }
        Some(ContentControl {
            properties: self.child("sdtPr"),
            content: self.child("sdtContent")?,
        })
    }
    pub fn ruby(self) -> Option<Ruby<'a>> {
        if !self.is_word() || self.name() != "ruby" {
            return None;
        }
        Some(Ruby {
            base: self.child("rubyBase")?,
            annotation: self.child("rt")?,
        })
    }
    pub fn relationship_attributes(self) -> impl Iterator<Item = (&'a str, &'a str)> + 'a {
        self.0
            .attributes()
            .filter(|a| {
                matches!(
                    a.namespace(),
                    Some(
                        "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                            | "http://purl.oclc.org/ooxml/officeDocument/relationships"
                    )
                )
            })
            .map(|a| (a.name(), a.value()))
    }
    pub fn with_ruby_text(self, base: &str, annotation: &str) -> Result<String, PackageError> {
        let ruby = self
            .ruby()
            .ok_or_else(|| PackageError::Invalid("Expected ruby".into()))?;
        let offset = self.range().start;
        let mut edits = vec![];
        for (node, value) in [(ruby.base, base), (ruby.annotation, annotation)] {
            if node.word_text() != value {
                let r = node.range();
                edits.push((
                    r.start - offset..r.end - offset,
                    node.replace_single_text(value)?,
                ));
            }
        }
        patch::splice(self.raw(), edits)
    }
}
