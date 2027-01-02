//! Read-only WordprocessingML views. Keep lexical values and part-relative ranges.
//! No writer defaults, layout decisions or application-specific identifiers.
mod advanced;
pub use advanced::{ContentControl, Ruby};
mod objects;
mod review;
use super::{DocxPackage, PackageError, STRICT_WORD_NS, WORD_NS};
pub use objects::*;
pub use review::comments_root;
use roxmltree::{Document, Node};
use std::collections::BTreeMap;

pub fn parse_main(input: &str) -> Result<Document<'_>, PackageError> {
    super::xml(input.as_bytes(), "Word main part", 400000)
}
pub fn main_body<'a>(doc: &'a Document<'a>) -> Option<WordNode<'a>> {
    WordNode(doc.root_element()).child("body")
}

pub fn story_root<'a>(doc: &'a Document<'a>) -> Option<WordNode<'a>> {
    let root = WordNode(doc.root_element());
    (root.is_word() && matches!(root.name(), "hdr" | "ftr")).then_some(root)
}

pub struct WordParts<'a> {
    pub main: Document<'a>,
    pub styles: Option<(&'a str, Document<'a>)>,
    pub numbering: Option<(&'a str, Document<'a>)>,
    pub theme: Option<(&'a str, Document<'a>)>,
}
const DRAW: &str = "http://schemas.openxmlformats.org/drawingml/2006/main";
const STRICT_DRAW: &str = "http://purl.oclc.org/ooxml/drawingml/main";
impl DocxPackage {
    fn word_related(
        &self,
        role: &str,
        root: &str,
    ) -> Result<Option<(&str, Document<'_>)>, PackageError> {
        let rels = self.relationships.get(&self.main_part);
        let path = rels.into_iter().flat_map(|r| r.values()).find_map(|r| {
            let (prefix, name) = r.kind.rsplit_once('/')?;
            if name != role
                || !matches!(
                    prefix,
                    "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                        | "http://purl.oclc.org/ooxml/officeDocument/relationships"
                )
            {
                return None;
            }
            r.resolved.as_deref()
        });
        let Some(path) = path.filter(|p| self.parts.contains_key(*p)) else {
            return Ok(None);
        };
        let doc = self.xml(path)?;
        let tag = doc.root_element().tag_name();
        let valid = if role == "theme" {
            matches!(tag.namespace(), Some(DRAW | STRICT_DRAW))
        } else {
            matches!(tag.namespace(), Some(WORD_NS | STRICT_WORD_NS))
        };
        if !valid || tag.name() != root {
            return Err(PackageError::Invalid(format!(
                "Unexpected {role} root: {path}"
            )));
        }
        Ok(Some((path, doc)))
    }
    pub fn story_part(&self, reference: WordNode<'_>) -> Option<&str> {
        let role = match reference.name() {
            "headerReference" => "header",
            "footerReference" => "footer",
            _ => return None,
        };
        let rel = self
            .relationships
            .get(&self.main_part)?
            .get(reference.relationship_id()?)?;
        let (prefix, kind) = rel.kind.rsplit_once('/')?;
        if !matches!(
            prefix,
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                | "http://purl.oclc.org/ooxml/officeDocument/relationships"
        ) || kind != role
        {
            return None;
        }
        rel.resolved
            .as_deref()
            .filter(|p| self.parts.contains_key(*p))
    }
    pub fn even_and_odd_headers(&self) -> Result<bool, PackageError> {
        Ok(self
            .word_related("settings", "settings")?
            .is_some_and(|(_, doc)| {
                WordNode(doc.root_element())
                    .child("evenAndOddHeaders")
                    .is_some_and(WordNode::on)
            }))
    }
    pub fn word_parts(&self) -> Result<WordParts<'_>, PackageError> {
        Ok(WordParts {
            main: self.xml(&self.main_part)?,
            styles: self.word_related("styles", "styles")?,
            numbering: self.word_related("numbering", "numbering")?,
            theme: self.word_related("theme", "theme")?,
        })
    }
}

#[derive(Clone, Copy)]
pub struct WordNode<'a>(Node<'a, 'a>);
impl<'a> WordNode<'a> {
    pub fn elements(self) -> impl Iterator<Item = Self> + 'a {
        self.0.children().filter(|n| n.is_element()).map(Self)
    }
    pub fn is_word(self) -> bool {
        matches!(
            self.0.tag_name().namespace(),
            Some(WORD_NS | STRICT_WORD_NS)
        )
    }
    pub fn raw(self) -> &'a str {
        &self.0.document().input_text()[self.range()]
    }
    pub fn visible_text(self) -> String {
        self.0
            .descendants()
            .filter(|n| {
                n.is_element()
                    && n.tag_name().name() == "t"
                    && matches!(n.tag_name().namespace(), Some(WORD_NS | STRICT_WORD_NS))
            })
            .filter_map(|n| n.text())
            .flat_map(str::chars)
            .take(120)
            .collect()
    }
    pub fn qualified_name(self) -> &'a str {
        self.raw()[1..]
            .split(|c: char| c.is_whitespace() || c == '/' || c == '>')
            .next()
            .unwrap_or("")
    }
    pub fn replace_content(self, content: &str) -> Result<String, PackageError> {
        super::patch::inner(self.0, content)
    }
    pub fn name(self) -> &'a str {
        self.0.tag_name().name()
    }
    pub fn range(self) -> std::ops::Range<usize> {
        self.0.range()
    }
    pub fn attr(self, key: &str) -> Option<&'a str> {
        self.0
            .attribute((self.0.tag_name().namespace()?, key))
            .or_else(|| self.0.attribute(key))
    }
    /// Section properties attached to a paragraph, or the final body.
    pub fn section_properties(self) -> Option<Self> {
        match self.name() {
            "p" => self.child("pPr")?.child("sectPr"),
            "body" => self.child("sectPr"),
            _ => None,
        }
    }
    pub fn relationship_id(self) -> Option<&'a str> {
        [
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
            "http://purl.oclc.org/ooxml/officeDocument/relationships",
        ]
        .into_iter()
        .find_map(|ns| self.0.attribute((ns, "id")))
    }
    /// Patch Word attributes without rewriting extension attributes or children.
    pub fn with_attributes(self, attrs: &[(&str, String)]) -> Result<String, PackageError> {
        let ns = self
            .0
            .tag_name()
            .namespace()
            .filter(|_| self.is_word())
            .ok_or_else(|| PackageError::Invalid("Expected Word element".into()))?;
        let mut edits = vec![];
        let mut extra = String::new();
        let prefix = self.0.lookup_prefix(ns);
        let mut fresh = "wpAttr".to_owned();
        while self.0.lookup_namespace_uri(Some(&fresh)).is_some() {
            fresh.push('_');
        }
        for (name, value) in attrs {
            if name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphabetic()) {
                return Err(PackageError::Invalid("Invalid Word attribute".into()));
            }
            let value = super::patch::escape(value).replace('\'', "&apos;");
            if let Some(a) = self
                .0
                .attribute_node((ns, *name))
                .or_else(|| self.0.attribute_node(*name))
            {
                let r = a.range_value();
                let start = self.range().start;
                edits.push((r.start - start..r.end - start, value));
            } else {
                if extra.is_empty() && prefix.is_none() {
                    extra.push_str(&format!(r#" xmlns:{fresh}="{ns}""#));
                }
                extra.push_str(&format!(
                    r#" {}:{name}="{value}""#,
                    prefix.unwrap_or(&fresh)
                ));
            }
        }
        let pos = self.qualified_name().len() + 1;
        edits.push((pos..pos, extra));
        super::patch::splice(self.raw(), edits)
    }
    pub fn without_attribute(self, name: &str) -> Result<String, PackageError> {
        let Some(a) = self
            .0
            .tag_name()
            .namespace()
            .and_then(|ns| self.0.attribute_node((ns, name)))
            .or_else(|| self.0.attribute_node(name))
        else {
            return Ok(self.raw().into());
        };
        let r = a.range();
        let offset = self.range().start;
        super::patch::splice(
            self.raw(),
            vec![(r.start - offset..r.end - offset, String::new())],
        )
    }
    pub fn paragraph_id(self) -> Option<&'a str> {
        self.0.attribute((
            "http://schemas.microsoft.com/office/word/2010/wordml",
            "paraId",
        ))
    }
    pub fn value(self) -> Option<&'a str> {
        self.attr("val")
    }
    pub fn on(self) -> bool {
        !matches!(self.value(), Some("0" | "false" | "off" | "none"))
    }
    pub fn children(self) -> impl Iterator<Item = Self> + 'a {
        let ns = self.0.tag_name().namespace();
        self.0
            .children()
            .filter(move |c| c.is_element() && c.tag_name().namespace() == ns)
            .map(Self)
    }
    pub fn child(self, key: &str) -> Option<Self> {
        self.children().find(|c| c.name() == key)
    }
    pub fn attributes(self) -> BTreeMap<&'a str, &'a str> {
        self.0
            .attributes()
            .filter(|a| a.namespace().is_none() || a.namespace() == self.0.tag_name().namespace())
            .map(|a| (a.name(), a.value()))
            .collect()
    }
    pub fn runs(self) -> impl Iterator<Item = Self> + 'a {
        let ns = self.0.tag_name().namespace().unwrap();
        self.0
            .descendants()
            .filter(move |r| {
                r.has_tag_name((ns, "r"))
                    && r.ancestors().find(|a| a.has_tag_name((ns, "p"))) == Some(self.0)
                    && !r
                        .ancestors()
                        .any(|a| a.has_tag_name((ns, "del")) || a.has_tag_name((ns, "moveFrom")))
            })
            .map(Self)
    }
    pub fn inline(self) -> Inline<'a> {
        match self.name() {
            "t" => Inline::Text(self.0.text().unwrap_or("")),
            "tab" | "ptab" => Inline::Tab,
            "noBreakHyphen" => Inline::Text("‑"),
            "softHyphen" => Inline::Text("­"),
            "br" | "cr" => Inline::Break(self.attr("type").unwrap_or("textWrapping")),
            "drawing" | "pict" => Inline::Drawing,
            _ => Inline::Other,
        }
    }
}
pub enum Inline<'a> {
    Text(&'a str),
    Tab,
    Break(&'a str),
    Drawing,
    Other,
}

#[derive(Default)]
pub struct ThemeScheme {
    pub colors: BTreeMap<String, String>,
    pub fonts: BTreeMap<String, String>,
}
impl WordParts<'_> {
    pub fn body(&self) -> Option<WordNode<'_>> {
        main_body(&self.main)
    }
    pub fn paragraphs(&self) -> impl Iterator<Item = WordNode<'_>> {
        let ns = self.main.root_element().tag_name().namespace().unwrap();
        self.body()
            .into_iter()
            .flat_map(|b| b.0.descendants())
            .filter(move |n| {
                n.has_tag_name((ns, "p"))
                    && !n.ancestors().any(|a| {
                        matches!(a.tag_name().name(), "txbxContent" | "del" | "moveFrom")
                            && a.tag_name().namespace() == Some(ns)
                    })
            })
            .map(WordNode)
    }
    pub fn numbering_root(&self) -> Option<WordNode<'_>> {
        self.numbering
            .as_ref()
            .map(|(_, d)| WordNode(d.root_element()))
    }
    pub fn styles_root(&self) -> Option<WordNode<'_>> {
        self.styles
            .as_ref()
            .map(|(_, d)| WordNode(d.root_element()))
    }
    pub fn theme_scheme(&self) -> Option<ThemeScheme> {
        let root = WordNode(self.theme.as_ref()?.1.root_element()).child("themeElements")?;
        let mut result = ThemeScheme::default();
        if let Some(colors) = root.child("clrScheme") {
            for slot in colors.children() {
                let Some(c) = slot.children().next() else {
                    continue;
                };
                let val = match c.name() {
                    "srgbClr" => c.0.attribute("val"),
                    "sysClr" => c.0.attribute("lastClr"),
                    _ => None,
                };
                if let Some(v) = val {
                    result.colors.insert(slot.name().into(), v.into());
                }
            }
        }
        if let Some(fonts) = root.child("fontScheme") {
            for family in fonts
                .children()
                .filter(|f| matches!(f.name(), "majorFont" | "minorFont"))
            {
                for slot in family.children() {
                    let key = slot.0.attribute("script").unwrap_or(slot.name());
                    if let Some(face) = slot.0.attribute("typeface").filter(|v| !v.is_empty()) {
                        result
                            .fonts
                            .insert(format!("{}.{}", family.name(), key), face.into());
                    }
                }
            }
        }
        Some(result)
    }
}
