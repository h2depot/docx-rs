//! Scoped relationship and Word object views. No target is fetched.
use super::*;
use crate::package::{patch, Relationship};
const REL: [&str; 2] = [
    "http://schemas.openxmlformats.org/officeDocument/2006/relationships",
    "http://purl.oclc.org/ooxml/officeDocument/relationships",
];
fn is(n: Node, name: &str, wp: bool) -> bool {
    n.is_element()
        && n.tag_name().name() == name
        && if wp {
            matches!(
                n.tag_name().namespace(),
                Some(
                    "http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing"
                        | "http://purl.oclc.org/ooxml/drawingml/wordprocessingDrawing"
                )
            )
        } else {
            matches!(n.tag_name().namespace(), Some(DRAW | STRICT_DRAW))
        }
}
pub struct Picture<'a> {
    pub id: &'a str,
    pub linked: bool,
    pub floating: bool,
    pub alt: Option<&'a str>,
    pub extent: Option<(i64, i64)>,
}
impl<'a> WordNode<'a> {
    pub fn picture(self) -> Option<Picture<'a>> {
        let mut images = self.0.descendants().filter(|n| {
            is(*n, "blip", false) || n.has_tag_name(("urn:schemas-microsoft-com:vml", "imagedata"))
        });
        let image = images.next()?;
        if images.next().is_some() {
            return None;
        }
        let attr = |k| REL.iter().find_map(|ns| image.attribute((*ns, k)));
        let embedded = attr("embed").or_else(|| attr("id"));
        let id = embedded.or_else(|| attr("link"))?;
        let extent = self
            .0
            .descendants()
            .find(|n| is(*n, "extent", true))
            .and_then(|e| {
                Some((
                    e.attribute("cx")?.parse().ok()?,
                    e.attribute("cy")?.parse().ok()?,
                ))
            });
        let alt = self
            .0
            .descendants()
            .find(|n| is(*n, "docPr", true))
            .and_then(|d| d.attribute("descr").or_else(|| d.attribute("title")));
        Some(Picture {
            id,
            linked: embedded.is_none(),
            floating: self.0.descendants().any(|n| is(n, "anchor", true)),
            alt,
            extent,
        })
    }
    pub fn resize_picture(self, cx: i64, cy: i64) -> Result<String, PackageError> {
        if cx <= 0 || cy <= 0 || self.picture().and_then(|v| v.extent).is_none() {
            return Err(PackageError::Invalid("Picture extent".into()));
        }
        let mut edits = vec![];
        for n in self.0.descendants().filter(|n| {
            is(*n, "extent", true)
                || (is(*n, "ext", false) && n.parent().is_some_and(|p| is(p, "xfrm", false)))
        }) {
            for (k, v) in [("cx", cx), ("cy", cy)] {
                if let Some(a) = n.attribute_node(k) {
                    let r = a.range_value();
                    let offset = self.range().start;
                    edits.push((r.start - offset..r.end - offset, v.to_string()));
                }
            }
        }
        patch::splice(self.raw(), edits)
    }
    fn texts(self) -> impl Iterator<Item = Self> + 'a {
        self.0
            .descendants()
            .filter(|n| {
                n.is_element()
                    && n.tag_name().name() == "t"
                    && matches!(n.tag_name().namespace(), Some(WORD_NS | STRICT_WORD_NS))
            })
            .map(Self)
    }
    pub fn word_text(self) -> String {
        self.texts().filter_map(Self::text_value).collect()
    }
    pub fn text_value(self) -> Option<&'a str> {
        self.0.text()
    }
    pub fn single_text(self) -> Option<Self> {
        let mut it = self.texts();
        let n = it.next()?;
        it.next().is_none().then_some(n)
    }
    pub fn replace_single_text(self, value: &str) -> Result<String, PackageError> {
        let t = self
            .single_text()
            .ok_or_else(|| PackageError::Invalid("Expected one text node".into()))?;
        let offset = self.range().start;
        let r = t.range();
        patch::splice(
            self.raw(),
            vec![(
                r.start - offset..r.end - offset,
                t.replace_content(&patch::escape(value))?,
            )],
        )
    }
}
pub fn note_root<'a>(doc: &'a Document<'a>) -> Option<WordNode<'a>> {
    let root = WordNode(doc.root_element());
    (root.is_word() && matches!(root.name(), "footnotes" | "endnotes")).then_some(root)
}
impl DocxPackage {
    pub fn notes(&self, end: bool) -> Result<Option<(&str, Document<'_>)>, PackageError> {
        let name = if end { "endnotes" } else { "footnotes" };
        self.word_related(name, name)
    }
    pub fn word_relationship(&self, part: &str, id: &str, role: &str) -> Option<&Relationship> {
        let r = self.relationships.get(part)?.get(id)?;
        let (ns, name) = r.kind.rsplit_once('/')?;
        (REL.contains(&ns) && name == role).then_some(r)
    }
    pub fn relationship_path(&self, part: &str) -> Option<String> {
        let (prefix, name) = part
            .rsplit_once('/')
            .map(|(d, n)| (format!("{d}/"), n))
            .unwrap_or((String::new(), part));
        let path = format!("{prefix}_rels/{name}.rels");
        self.parts.contains_key(&path).then_some(path)
    }
}
pub fn retarget_external(
    input: &str,
    targets: &BTreeMap<String, String>,
) -> Result<String, PackageError> {
    let xml = super::super::xml(input.as_bytes(), "Relationships", 400000)?;
    let mut edits = vec![];
    for n in xml
        .root_element()
        .children()
        .filter(|n| n.attribute("TargetMode") == Some("External"))
    {
        if let Some(value) = n.attribute("Id").and_then(|k| targets.get(k)) {
            let a = n
                .attribute_node("Target")
                .ok_or_else(|| PackageError::Invalid("Missing Target".into()))?;
            edits.push((
                a.range_value(),
                patch::escape(value).replace('\'', "&apos;"),
            ));
        }
    }
    if edits.len() != targets.len() {
        return Err(PackageError::Invalid(
            "Missing external relationship".into(),
        ));
    }
    patch::splice(input, edits)
}
