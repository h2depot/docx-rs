//! Lossless OPC inspection, independent of the document builder. No extraction,
//! external resource loading, image decoding, or defaults from the writer.
use roxmltree::{Document, Node, ParsingOptions};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashSet},
    io::{Cursor, Read},
};
use zip::ZipArchive;

#[derive(Clone, Copy)]
pub struct PackageLimits {
    pub entries: usize,
    pub part_bytes: usize,
    pub total_bytes: usize,
    pub xml_depth: usize,
    pub xml_nodes: u32,
}

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("ZIP: {0}")]
    Zip(#[from] zip::result::ZipError),
    #[error("I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("Invalid OPC: {0}")]
    Invalid(String),
    #[error("Limit exceeded: {0}")]
    Limit(&'static str),
    #[error("Encrypted ZIP")]
    Encrypted,
}
use PackageError::{Invalid, Limit};
type Result<T> = std::result::Result<T, PackageError>;

/// Half-open byte offsets in the original decompressed part, including any BOM.
/// Parent is a zero-based index within this part; unknown elements are indexed too.
#[derive(Debug, Serialize)]
pub struct ElementRange {
    pub name: String,
    pub start: usize,
    pub end: usize,
    pub parent: Option<usize>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub content_type: Option<String>,
    pub size: usize,
    pub elements: Vec<ElementRange>,
    pub references: Vec<RelationshipUse>,
    #[serde(skip)]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Relationship {
    #[serde(rename = "type")]
    pub kind: String,
    pub target: String,
    pub target_mode: Option<String>,
    pub resolved: Option<String>,
    pub start: usize,
    pub end: usize,
}
/// The use site, not just the entry in the related .rels part.
#[derive(Debug, Serialize)]
pub struct RelationshipUse {
    pub element: usize,
    pub attribute: String,
    pub id: String,
}

pub type Relationships = BTreeMap<String, BTreeMap<String, Relationship>>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DocxPackage {
    pub main_part: String,
    pub parts: BTreeMap<String, Part>,
    /// "/" denotes the package root. IDs are local to each source part.
    pub relationships: Relationships,
    pub diagnostics: Vec<String>,
    #[serde(skip)]
    pub original: Vec<u8>,
    #[serde(skip)]
    node_limit: u32,
}

fn xml<'a>(bytes: &'a [u8], path: &str, nodes_limit: u32) -> Result<Document<'a>> {
    let text = std::str::from_utf8(bytes).map_err(|_| Invalid(format!("non-UTF8 XML: {path}")))?;
    Document::parse_with_options(
        text,
        ParsingOptions {
            allow_dtd: false,
            nodes_limit,
            ..Default::default()
        },
    )
    .map_err(|e| Invalid(format!("{path}: {e}")))
}

fn valid_path(path: &str) -> bool {
    !path.contains(['\\', ':', '\0', '?', '#'])
        && !path.split('/').any(|s| matches!(s, "" | "." | ".."))
}

fn unpack(bytes: &[u8], limits: PackageLimits) -> Result<BTreeMap<String, Part>> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    if archive.len() > limits.entries {
        return Err(Limit("ZIP entries"));
    }
    if archive.has_overlapping_files()? {
        return Err(Invalid("overlapping entries".into()));
    }
    crate::validate_ascii_part_names(bytes, &mut archive).map_err(|e| Invalid(e.to_string()))?;
    let mut parts = BTreeMap::new();
    let mut names = HashSet::new();
    let mut remaining = limits.total_bytes;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let path = entry.name()?.into_owned();
        if entry.encrypted() {
            return Err(PackageError::Encrypted);
        }
        if entry.is_symlink()
            || !valid_path(path.strip_suffix('/').unwrap_or(&path))
            || !names.insert(path.to_ascii_lowercase())
        {
            return Err(Invalid(format!("invalid or duplicate part: {path}")));
        }
        if entry.is_dir() {
            continue;
        }
        let size = entry.size();
        let max = remaining.min(limits.part_bytes);
        if size > max as u64 {
            return Err(Limit("uncompressed bytes"));
        }
        drop(entry);
        let mut data = Vec::new();
        archive
            .by_index(i)?
            .take((max as u64).saturating_add(1))
            .read_to_end(&mut data)?;
        if data.len() as u64 != size || data.len() > max {
            return Err(Invalid(format!("size: {path}")));
        }
        remaining -= data.len();
        parts.insert(
            path,
            Part {
                content_type: None,
                size: data.len(),
                elements: vec![],
                references: vec![],
                bytes: data,
            },
        );
    }
    Ok(parts)
}

fn attr<'a>(n: Node<'a, '_>, key: &str) -> Result<&'a str> {
    n.attribute(key)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Invalid(format!("missing {key}")))
}

const TYPES: &str = "[Content_Types].xml";
const RELS_MIME: &str = "application/vnd.openxmlformats-package.relationships+xml";
const MAIN_MIME: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml";
fn content_types(
    parts: &mut BTreeMap<String, Part>,
    limits: PackageLimits,
    issues: &mut Vec<String>,
) -> Result<()> {
    let manifest = parts.get(TYPES).ok_or_else(|| Invalid(TYPES.into()))?;
    let doc = xml(&manifest.bytes, TYPES, limits.xml_nodes)?;
    let root = doc.root_element();
    if !root.has_tag_name((
        "http://schemas.openxmlformats.org/package/2006/content-types",
        "Types",
    )) {
        return Err(Invalid(TYPES.into()));
    }
    let mut defaults = BTreeMap::new();
    let mut overrides = BTreeMap::new();
    for n in root.children().filter(Node::is_element) {
        let (map, key) = match n.tag_name().name() {
            "Default" => (&mut defaults, attr(n, "Extension")?.to_ascii_lowercase()),
            "Override" => (
                &mut overrides,
                attr(n, "PartName")?
                    .strip_prefix('/')
                    .ok_or_else(|| Invalid("PartName".into()))?
                    .to_owned(),
            ),
            _ => continue,
        };
        if map
            .insert(key, attr(n, "ContentType")?.to_owned())
            .is_some()
        {
            return Err(Invalid("duplicate content type".into()));
        }
    }
    for (name, part) in parts.iter_mut() {
        if name == TYPES {
            continue;
        }
        part.content_type = overrides.remove(name).or_else(|| {
            defaults
                .get(&name.rsplit('.').next()?.to_ascii_lowercase())
                .cloned()
        });
        if part.content_type.is_none() {
            issues.push(format!("Missing content type: {name}"))
        }
        if name.ends_with(".rels") && part.content_type.as_deref() != Some(RELS_MIME) {
            return Err(Invalid(format!("relationship content type: {name}")));
        }
    }
    for name in overrides.keys() {
        issues.push(format!("Missing override part: {name}"))
    }
    Ok(())
}

fn source_of(path: &str) -> Result<String> {
    if path == "_rels/.rels" {
        return Ok("/".into());
    }
    let file = path.strip_suffix(".rels").unwrap_or(path);
    if let Some(name) = file.strip_prefix("_rels/") {
        return Ok(name.into());
    }
    let (dir, name) = file
        .rsplit_once("/_rels/")
        .ok_or_else(|| Invalid(path.into()))?;
    Ok(format!("{dir}/{name}"))
}

fn resolve(source: &str, target: &str) -> Result<String> {
    let path = target.split(['#', '?']).next().unwrap_or("");
    if path.is_empty() && source != "/" {
        return Ok(source.into());
    }
    let mut stack = vec![];
    if !path.starts_with('/') && source != "/" {
        stack.extend(source.split('/'));
        stack.pop();
    }
    for segment in path.trim_start_matches('/').split('/') {
        match segment {
            "." => {}
            ".." => {
                stack
                    .pop()
                    .ok_or_else(|| Invalid("relationship outside package".into()))?;
            }
            s => stack.push(s),
        }
    }
    let name = stack.join("/");
    if !valid_path(&name) || target.starts_with("//") {
        return Err(Invalid(format!("internal target: {target}")));
    }
    Ok(name)
}

fn read_relationships(doc: &Document, path: &str, rels: &mut Relationships) -> Result<()> {
    let root = doc.root_element();
    let ns = "http://schemas.openxmlformats.org/package/2006/relationships";
    if !root.has_tag_name((ns, "Relationships")) {
        return Err(Invalid(path.into()));
    }
    let source = source_of(path)?;
    let local = rels.entry(source.clone()).or_default();
    for n in root
        .children()
        .filter(|n| n.has_tag_name((ns, "Relationship")))
    {
        let id = attr(n, "Id")?;
        let target = attr(n, "Target")?;
        let mode = n.attribute("TargetMode");
        let resolved = match mode {
            Some("External") => None,
            None | Some("Internal") => Some(resolve(&source, target)?),
            _ => return Err(Invalid(format!("TargetMode: {path}"))),
        };
        let rel = Relationship {
            kind: attr(n, "Type")?.into(),
            target: target.into(),
            target_mode: mode.map(String::from),
            resolved,
            start: n.range().start,
            end: n.range().end,
        };
        if local.insert(id.into(), rel).is_some() {
            return Err(Invalid(format!("duplicate relationship: {source} {id}")));
        }
    }
    Ok(())
}

pub const WORD_NS: &str = "http://schemas.openxmlformats.org/wordprocessingml/2006/main";
pub const STRICT_WORD_NS: &str = "http://purl.oclc.org/ooxml/wordprocessingml/main";
impl DocxPackage {
    pub fn xml(&self, name: &str) -> Result<Document<'_>> {
        let part = self.parts.get(name).ok_or_else(|| Invalid(name.into()))?;
        xml(&part.bytes, name, self.node_limit)
    }
}

/// Inspect a DOCX without rebuilding its parts or dropping unknown markup.
pub fn read_docx_preserving_source(
    original: Vec<u8>,
    limits: PackageLimits,
) -> Result<DocxPackage> {
    let mut parts = unpack(&original, limits)?;
    let mut diagnostics = vec![];
    let mut relationships = Relationships::new();
    content_types(&mut parts, limits, &mut diagnostics)?;
    let mut remaining = limits.xml_nodes;
    for (name, part) in &mut parts {
        let mime = part.content_type.as_deref().unwrap_or("");
        if !name.ends_with(".xml")
            && !name.ends_with(".rels")
            && !mime.ends_with("+xml")
            && !mime.ends_with("/xml")
        {
            continue;
        }
        let doc = xml(&part.bytes, name, remaining)?;
        let mut stack: Vec<usize> = vec![];
        for n in doc.descendants().filter(Node::is_element) {
            let range = n.range();
            while stack
                .last()
                .is_some_and(|i| part.elements[*i].end <= range.start)
            {
                stack.pop();
            }
            if stack.len() >= limits.xml_depth {
                return Err(Limit("XML depth"));
            }
            let index = part.elements.len();
            part.elements.push(ElementRange {
                name: n.tag_name().name().into(),
                start: range.start,
                end: range.end,
                parent: stack.last().copied(),
            });
            for attr in n.attributes() {
                if matches!(
                    attr.namespace(),
                    Some(
                        "http://schemas.openxmlformats.org/officeDocument/2006/relationships"
                            | "http://purl.oclc.org/ooxml/officeDocument/relationships"
                    )
                ) {
                    part.references.push(RelationshipUse {
                        element: index,
                        attribute: attr.name().into(),
                        id: attr.value().into(),
                    });
                }
            }
            stack.push(index);
        }
        remaining = remaining
            .checked_sub(doc.descendants().count() as u32)
            .ok_or(Limit("XML nodes"))?;
        if name.ends_with(".rels") {
            read_relationships(&doc, name, &mut relationships)?
        }
    }
    let mut main =
        relationships
            .get("/")
            .ok_or_else(|| Invalid("_rels/.rels".into()))?
            .values()
            .filter(|r| {
                matches!(r.kind.as_str(),
        "http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument"|
        "http://purl.oclc.org/ooxml/officeDocument/relationships/officeDocument")
            });
    let main_part = main
        .next()
        .and_then(|r| r.resolved.clone())
        .ok_or_else(|| Invalid("officeDocument".into()))?;
    if main.next().is_some()
        || parts
            .get(&main_part)
            .and_then(|p| p.content_type.as_deref())
            != Some(MAIN_MIME)
    {
        return Err(Invalid("main part or content type".into()));
    }
    for (name, part) in &parts {
        let mut missing = HashSet::new();
        for r in &part.references {
            if !relationships
                .get(name)
                .is_some_and(|rels| rels.contains_key(&r.id))
                && missing.insert(&r.id)
            {
                diagnostics.push(format!("Missing relationship: {name} {}", r.id));
            }
        }
    }
    for (source, rels) in &relationships {
        if source != "/" && !parts.contains_key(source) {
            diagnostics.push(format!("Missing relationship source: {source}"))
        }
        for (id, r) in rels {
            if let Some(path) = &r.resolved {
                if !parts.contains_key(path) {
                    diagnostics.push(format!("Missing target: {source} {id} -> {path}"))
                }
            }
        }
    }
    let package = DocxPackage {
        main_part,
        parts,
        relationships,
        diagnostics,
        original,
        node_limit: limits.xml_nodes,
    };
    {
        let doc = package.xml(&package.main_part)?;
        let root = doc.root_element();
        let ns = root.tag_name().namespace().unwrap_or("");
        if !matches!(ns, WORD_NS | STRICT_WORD_NS)
            || !root.has_tag_name((ns, "document"))
            || !root.children().any(|n| n.has_tag_name((ns, "body")))
        {
            return Err(Invalid("Word document body".into()));
        }
    }
    Ok(package)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    const LIMITS: PackageLimits = PackageLimits {
        entries: 20,
        part_bytes: 8192,
        total_bytes: 32768,
        xml_depth: 12,
        xml_nodes: 500,
    };
    const RN: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
    const RR: &str = "http://purl.oclc.org/ooxml/officeDocument/relationships";
    fn sample(extra: &str, body: &str) -> Vec<u8> {
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let types = format!(
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="{RELS_MIME}"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="jpg" ContentType="image/jpeg"/><Override PartName="/alt/main.xml" ContentType="{MAIN_MIME}"/></Types>"#
        );
        let root = format!(
            r#"<Relationships xmlns="{RN}"><Relationship Id="doc" Type="{RR}/officeDocument" Target="alt/main.xml"/></Relationships>"#
        );
        let xml=format!("\u{feff}<x:document xmlns:x='{STRICT_WORD_NS}' xmlns:r='{RR}' xmlns:z='test'><x:body><x:p>日本語{body}</x:p></x:body></x:document>");
        let rels = format!(
            r#"<Relationships xmlns="{RN}"><Relationship Id="r1" Type="{RR}/image" Target="../img/a.jpg"/>{extra}</Relationships>"#
        );
        let header = format!(
            r#"<Relationships xmlns="{RN}"><Relationship Id="r1" Type="{RR}/image" TargetMode="External" Target="https://example.invalid/a.jpg"/></Relationships>"#
        );
        for (name, data) in [
            (TYPES, types.as_bytes()),
            ("_rels/.rels", root.as_bytes()),
            ("alt/main.xml", xml.as_bytes()),
            ("alt/_rels/main.xml.rels", rels.as_bytes()),
            ("alt/header.xml", b"<header/>"),
            ("alt/_rels/header.xml.rels", header.as_bytes()),
            ("img/a.jpg", b"\xef\xbb\xbf\xff\xd8"),
        ] {
            writer
                .start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap().into_inner()
    }

    #[test]
    fn strict_parts_ranges_and_scoped_relationships() {
        let unknown = "<z:unknown r:embed='r1' r:link='missing'/>";
        let data = sample("", unknown);
        let pkg = read_docx_preserving_source(data.clone(), LIMITS).unwrap();
        assert_eq!(pkg.original, data);
        assert_eq!(pkg.main_part, "alt/main.xml");
        let p = &pkg.parts["alt/main.xml"];
        let e = &p.elements[p.references[0].element];
        assert_eq!(&p.bytes[e.start..e.end], unknown.as_bytes());
        assert_eq!(p.elements[e.parent.unwrap()].name, "p");
        assert_eq!(pkg.parts["img/a.jpg"].bytes, b"\xef\xbb\xbf\xff\xd8");
        assert_eq!(
            pkg.relationships["alt/main.xml"]["r1"].resolved.as_deref(),
            Some("img/a.jpg")
        );
        assert_eq!(
            pkg.relationships["alt/header.xml"]["r1"]
                .target_mode
                .as_deref(),
            Some("External")
        );
        assert_eq!(pkg.relationships["alt/header.xml"]["r1"].resolved, None);
        assert!(pkg.diagnostics.iter().any(|d| d.contains("missing")));
    }
    #[test]
    fn rejects_invalid_input_and_respects_budgets() {
        for data in [
            sample("", "<broken>"),
            sample("<Relationship Id='r1' Type='image' Target='b'/>", ""),
            sample(
                "<Relationship Id='r2' Type='image' Target='../../out'/>",
                "",
            ),
        ] {
            assert!(read_docx_preserving_source(data, LIMITS).is_err());
        }
        for limits in [
            PackageLimits {
                xml_depth: 2,
                ..LIMITS
            },
            PackageLimits {
                entries: 3,
                ..LIMITS
            },
            PackageLimits {
                total_bytes: 80,
                ..LIMITS
            },
            PackageLimits {
                xml_nodes: 3,
                ..LIMITS
            },
            PackageLimits {
                part_bytes: 100,
                ..LIMITS
            },
        ] {
            assert!(read_docx_preserving_source(sample("", ""), limits).is_err());
        }
        let p = read_docx_preserving_source(
            sample(
                "<Relationship Id='r2' Type='image' Target='missing.jpg'/>",
                "",
            ),
            LIMITS,
        )
        .unwrap();
        assert!(p.diagnostics.iter().any(|d| d.contains("missing.jpg")));
    }
}
pub mod word;
pub mod patch;
