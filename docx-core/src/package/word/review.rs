//! Word review markup. Expose original spans, not an application acceptance policy.
use super::*;
use crate::package::patch;

impl DocxPackage {
    pub fn comments(&self) -> Result<Option<(&str, Document<'_>)>, PackageError> {
        self.word_related("comments", "comments")
    }
}
pub fn comments_root<'a>(doc: &'a Document<'a>) -> Option<WordNode<'a>> {
    let n = WordNode(doc.root_element());
    (n.is_word() && n.name() == "comments").then_some(n)
}
impl<'a> WordNode<'a> {
    pub fn review_elements(self) -> impl Iterator<Item = Self> + 'a {
        self.0
            .descendants()
            .filter(|n| n.is_element())
            .map(Self)
            .filter(|n| {
                n.is_word()
                    && matches!(
                        n.name(),
                        "commentRangeStart"
                            | "commentRangeEnd"
                            | "commentReference"
                            | "ins"
                            | "del"
                            | "moveFrom"
                            | "moveTo"
                            | "rPrChange"
                            | "pPrChange"
                            | "tblPrChange"
                            | "tcPrChange"
                            | "trPrChange"
                            | "sectPrChange"
                    )
            })
    }
    pub fn revision_text(self) -> String {
        self.0
            .descendants()
            .filter(|n| n.is_element())
            .map(Self)
            .filter(|n| n.is_word() && matches!(n.name(), "t" | "delText"))
            .filter_map(Self::text_value)
            .collect()
    }
    /// Only plain runs can be detached without also rewriting nested ranges.
    pub fn is_text_revision(self) -> bool {
        if !self.is_word() || !matches!(self.name(), "ins" | "del") || self.child("r").is_none() {
            return false;
        }
        let text = if self.name() == "ins" { "t" } else { "delText" };
        self.elements().all(|r| {
            r.is_word()
                && r.name() == "r"
                && r.child(text).is_some()
                && r.elements().all(|c| {
                    c.is_word()
                        && (c.name() == "rPr"
                            || (c.name() == text && c.text_value().is_some_and(|v| !v.is_empty())))
                })
        }) && self.review_elements().count() == 1
    }
    pub fn detached_runs(self) -> Result<String, PackageError> {
        if !self.is_text_revision() {
            return Err(PackageError::Invalid("Not a text revision".into()));
        }
        let mut out = String::new();
        for r in self.children() {
            let mut edits = Vec::new();
            for t in r.children().filter(|v| v.name() == "delText") {
                let xml = t.raw();
                let start = t.qualified_name().len() + 1 - "delText".len();
                let end = xml
                    .rfind("</")
                    .ok_or_else(|| PackageError::Invalid("delText end".into()))?
                    + start
                    + 1;
                let local = patch::splice(
                    xml,
                    vec![(start..start + 7, "t".into()), (end..end + 7, "t".into())],
                )?;
                let offset = r.range().start;
                edits.push((t.range().start - offset..t.range().end - offset, local));
            }
            out.push_str(&patch::splice(r.raw(), edits)?);
        }
        Ok(out)
    }
}
