//! Offset-based edits of original UTF-8 parts. All offsets refer to the same input.
use super::*;
use std::{io::Write, ops::Range};

pub fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\r', "&#13;")
}
pub fn splice(input: &str, mut edits: Vec<(Range<usize>, String)>) -> Result<String> {
    edits.sort_by_key(|(r, _)| (r.start, r.end));
    let mut out = String::new();
    let mut pos = 0;
    for (range, value) in edits {
        if range.start < pos || input.get(range.clone()).is_none() {
            return Err(Invalid("Overlapping or invalid XML range".into()));
        }
        out.push_str(&input[pos..range.start]);
        out.push_str(&value);
        pos = range.end;
    }
    out.push_str(&input[pos..]);
    Ok(out)
}
pub(super) fn inner(node: Node, content: &str) -> Result<String> {
    let src = &node.document().input_text()[node.range()];
    let mut quote = None;
    for (i, c) in src.char_indices() {
        if let Some(q) = quote {
            if q == c {
                quote = None;
            }
            continue;
        }
        if matches!(c, '\'' | '"') {
            quote = Some(c);
            continue;
        }
        if c == '>' {
            if src[..i].ends_with('/') {
                let name = src[1..i - 1]
                    .split_whitespace()
                    .next()
                    .ok_or_else(|| Invalid("Element name".into()))?;
                return Ok(format!("{}>{content}</{name}>", &src[..i - 1]));
            }
            let end = src
                .rfind("</")
                .ok_or_else(|| Invalid("Element end".into()))?;
            return Ok(format!("{}{content}{}", &src[..=i], &src[end..]));
        }
    }
    Err(Invalid("Element start".into()))
}
/// Replace a keyed relationship or content-type declaration while keeping other entries.
fn upsert(src: &str, key: &str, id: &str, element: String) -> Result<String> {
    let doc = xml(src.as_bytes(), "OPC declarations", 400000)?;
    let root = doc.root_element();
    if let Some(existing) = root.children().find(|n| n.attribute(key) == Some(id)) {
        return splice(src, vec![(existing.range(), element)]);
    }
    let mut contents = String::new();
    for n in root.children() {
        contents.push_str(&src[n.range()]);
    }
    contents.push_str(&element);
    splice(src, vec![(root.range(), inner(root, &contents)?)])
}
pub fn content_type(src: &str, part: &str, mime: &str) -> Result<String> {
    if !valid_path(part) {
        return Err(Invalid(part.into()));
    }
    let path = format!("/{part}");
    upsert(
        src,
        "PartName",
        &path,
        format!(
            r#"<Override xmlns="http://schemas.openxmlformats.org/package/2006/content-types" PartName="{}" ContentType="{}"/>"#,
            escape(&path),
            escape(mime)
        ),
    )
}
pub fn relationship(
    src: &str,
    replace: Option<&str>,
    kind: &str,
    target: &str,
) -> Result<(String, String)> {
    let doc = xml(src.as_bytes(), "relationships", 400000)?;
    let ids: HashSet<_> = doc
        .root_element()
        .children()
        .filter_map(|n| n.attribute("Id"))
        .collect();
    let id = match replace {
        Some(id) if ids.contains(id) => id.to_owned(),
        Some(_) => return Err(Invalid("Missing relationship".into())),
        None => (1..)
            .map(|i| format!("rId{i}"))
            .find(|v| !ids.contains(v.as_str()))
            .unwrap(),
    };
    let element = format!(
        r#"<Relationship xmlns="http://schemas.openxmlformats.org/package/2006/relationships" Id="{}" Type="{}" Target="{}"/>"#,
        escape(&id),
        escape(kind),
        escape(target)
    );
    Ok((upsert(src, "Id", &id, element)?, id))
}
impl DocxPackage {
    pub fn rebuild(
        &self,
        mut changes: BTreeMap<String, Vec<u8>>,
        limits: PackageLimits,
    ) -> Result<Vec<u8>> {
        if changes.is_empty() {
            return Ok(self.original.clone());
        }
        if self
            .parts
            .keys()
            .any(|p| p.to_ascii_lowercase().starts_with("_xmlsignatures/"))
            || self
                .relationships
                .values()
                .flat_map(|r| r.values())
                .any(|r| r.kind.contains("digital-signature"))
        {
            return Err(Invalid("Digitally signed package".into()));
        }
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let mut archive = ZipArchive::new(Cursor::new(&self.original))?;
        for i in 0..archive.len() {
            let entry = archive.by_index_raw(i)?;
            let name = entry.name()?.into_owned();
            if !changes.contains_key(&name) {
                writer.raw_copy_file(entry)?;
            }
        }
        for (name, bytes) in std::mem::take(&mut changes) {
            if !valid_path(&name) {
                return Err(Invalid(name));
            }
            writer.start_file(name, zip::write::SimpleFileOptions::default())?;
            writer.write_all(&bytes)?;
        }
        let bytes = writer.finish()?.into_inner();
        let checked = read_docx_preserving_source(bytes, limits)?;
        if checked.main_part != self.main_part
            || checked
                .diagnostics
                .iter()
                .any(|d| !self.diagnostics.contains(d))
        {
            return Err(Invalid("Package integrity check failed".into()));
        }
        Ok(checked.original)
    }
}
