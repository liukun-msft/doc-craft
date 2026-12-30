use crate::docx::render_markdown_table;
use crate::error::{DocError, Result};
use crate::model::{
    parse_index_filter, truncate_markdown, DocFormat, InspectResult, ReadOptions, ReadResult,
};
use crate::security::atomic_write_bytes;
use lopdf::{Bookmark, Document, Object, ObjectId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfPageData {
    pub page: u32,
    pub text: String,
    pub char_count: usize,
    pub is_image_only: bool,
    pub detected_tables: Vec<Vec<Vec<String>>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PdfDocumentInfo {
    pub version: String,
    pub page_count: usize,
    pub encrypted: bool,
    pub metadata: BTreeMap<String, String>,
    pub outline: Vec<String>,
    pub image_only_pages: Vec<u32>,
    pub large_streams: Vec<(String, usize)>,
    pub pages: Vec<PdfPageData>,
}

pub fn parse_pdf_bytes(bytes: &[u8]) -> Result<PdfDocumentInfo> {
    let doc = Document::load_mem(bytes).map_err(|e| DocError::Pdf(e.to_string()))?;
    parse_pdf_doc(&doc)
}

pub fn parse_pdf_doc(doc: &Document) -> Result<PdfDocumentInfo> {
    let encrypted = doc.is_encrypted();
    let version = doc.version.clone();
    let pages_map = doc.get_pages();
    let page_count = pages_map.len();

    let mut metadata = BTreeMap::new();
    if let Ok(Object::Reference(info_id)) = doc.trailer.get(b"Info") {
        if let Ok(info_dict) = doc.get_dictionary(*info_id) {
            for key in [
                "Title", "Author", "Subject", "Keywords", "Creator", "Producer",
            ] {
                if let Ok(obj) = info_dict.get(key.as_bytes()) {
                    if let Some(val) = pdf_object_to_string(obj) {
                        if !val.trim().is_empty() {
                            metadata.insert(key.to_string(), val);
                        }
                    }
                }
            }
        }
    }

    let outline = extract_pdf_outline(doc);

    let mut large_streams = Vec::new();
    for (&(id, gen_num), obj) in &doc.objects {
        if let Object::Stream(stream) = obj {
            let sz = stream.content.len();
            if sz > 5 * 1024 * 1024 {
                large_streams.push((format!("{id} {gen_num} R"), sz));
            }
        }
    }

    let mut pages = Vec::with_capacity(page_count);
    let mut image_only_pages = Vec::new();

    for &page_num in pages_map.keys() {
        let raw_text = doc.extract_text(&[page_num]).unwrap_or_default();
        let cleaned = raw_text.replace("\r\n", "\n").trim().to_string();
        let char_count = cleaned.chars().filter(|c| !c.is_whitespace()).count();
        let is_image_only = char_count == 0;
        if is_image_only {
            image_only_pages.push(page_num);
        }
        let detected_tables = detect_heuristic_tables(&cleaned);
        pages.push(PdfPageData {
            page: page_num,
            text: cleaned,
            char_count,
            is_image_only,
            detected_tables,
        });
    }

    Ok(PdfDocumentInfo {
        version,
        page_count,
        encrypted,
        metadata,
        outline,
        image_only_pages,
        large_streams,
        pages,
    })
}

fn pdf_object_to_string(obj: &Object) -> Option<String> {
    match obj {
        Object::String(bytes, _) => {
            if bytes.starts_with(&[0xFE, 0xFF]) {
                // UTF-16BE BOM
                let u16s: Vec<u16> = bytes[2..]
                    .chunks_exact(2)
                    .map(|c| u16::from_be_bytes([c[0], c[1]]))
                    .collect();
                Some(String::from_utf16_lossy(&u16s))
            } else {
                Some(String::from_utf8_lossy(bytes).to_string())
            }
        }
        Object::Name(n) => Some(String::from_utf8_lossy(n).to_string()),
        _ => None,
    }
}

fn extract_pdf_outline(doc: &Document) -> Vec<String> {
    let mut out = Vec::new();
    let Ok(Object::Reference(root_id)) = doc.trailer.get(b"Root") else {
        return out;
    };
    let Ok(catalog) = doc.get_dictionary(*root_id) else {
        return out;
    };
    let Ok(Object::Reference(outlines_id)) = catalog.get(b"Outlines") else {
        return out;
    };
    let Ok(outlines_dict) = doc.get_dictionary(*outlines_id) else {
        return out;
    };
    let Ok(Object::Reference(first_id)) = outlines_dict.get(b"First") else {
        return out;
    };

    let mut visited = std::collections::HashSet::new();
    walk_outline_siblings(doc, *first_id, 0, &mut visited, &mut out);
    out
}

fn walk_outline_siblings(
    doc: &Document,
    mut current: ObjectId,
    depth: usize,
    visited: &mut std::collections::HashSet<ObjectId>,
    out: &mut Vec<String>,
) {
    if depth > 10 {
        return;
    }
    while visited.insert(current) {
        let Ok(dict) = doc.get_dictionary(current) else {
            break;
        };
        if let Ok(title_obj) = dict.get(b"Title") {
            if let Some(title) = pdf_object_to_string(title_obj) {
                let indent = "  ".repeat(depth);
                out.push(format!("{indent}- {}", title.trim()));
            }
        }
        if let Ok(Object::Reference(child)) = dict.get(b"First") {
            walk_outline_siblings(doc, *child, depth + 1, visited, out);
        }
        match dict.get(b"Next") {
            Ok(Object::Reference(next)) => current = *next,
            _ => break,
        }
    }
}

/// Heuristic table detector: groups consecutive lines split by 2+ spaces or tabs with consistent column counts.
fn detect_heuristic_tables(text: &str) -> Vec<Vec<Vec<String>>> {
    let mut tables = Vec::new();
    let mut current: Vec<Vec<String>> = Vec::new();
    let mut expected_cols = 0usize;

    for line in text.lines() {
        let cols: Vec<String> = split_columns(line);
        if cols.len() >= 2 {
            if expected_cols == 0 || cols.len() == expected_cols {
                expected_cols = cols.len();
                current.push(cols);
            } else {
                if current.len() >= 2 {
                    tables.push(std::mem::take(&mut current));
                } else {
                    current.clear();
                }
                expected_cols = cols.len();
                current.push(cols);
            }
        } else {
            if current.len() >= 2 {
                tables.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
            expected_cols = 0;
        }
    }
    if current.len() >= 2 {
        tables.push(current);
    }
    tables
}

fn split_columns(line: &str) -> Vec<String> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    if trimmed.contains('\t') {
        return trimmed
            .split('\t')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    let mut cols = Vec::new();
    let mut cur = String::new();
    let mut spaces = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' {
            spaces += 1;
        } else {
            if spaces >= 2 {
                if !cur.trim().is_empty() {
                    cols.push(cur.trim().to_string());
                }
                cur.clear();
            } else if spaces == 1 {
                cur.push(' ');
            }
            spaces = 0;
            cur.push(ch);
        }
    }
    if !cur.trim().is_empty() {
        cols.push(cur.trim().to_string());
    }
    cols
}

pub fn inspect_pdf(path: &Path) -> Result<InspectResult> {
    let bytes = fs::read(path)?;
    let info = parse_pdf_bytes(&bytes)?;
    let mut summary = BTreeMap::new();
    summary.insert("pdf_version".into(), serde_json::json!(info.version));
    summary.insert("page_count".into(), serde_json::json!(info.page_count));
    summary.insert("encrypted".into(), serde_json::json!(info.encrypted));
    summary.insert("metadata".into(), serde_json::json!(info.metadata));
    summary.insert(
        "image_only_pages".into(),
        serde_json::json!(info.image_only_pages),
    );
    let is_scanned = info.page_count > 0 && info.image_only_pages.len() == info.page_count;
    summary.insert("likely_scanned".into(), serde_json::json!(is_scanned));

    let mut warnings = Vec::new();
    if info.encrypted {
        warnings.push("PDF is encrypted".into());
    }
    if is_scanned {
        warnings.push("PDF appears to be image-only / scanned (0 extractable text)".into());
    } else if !info.image_only_pages.is_empty() {
        warnings.push(format!(
            "{} page(s) have no extractable text layer: {:?}",
            info.image_only_pages.len(),
            info.image_only_pages
        ));
    }

    Ok(InspectResult {
        path: path.display().to_string(),
        format: DocFormat::Pdf,
        file_bytes: bytes.len() as u64,
        summary,
        outline: info.outline,
        warnings,
    })
}

pub fn read_pdf(path: &Path, opts: &ReadOptions) -> Result<ReadResult> {
    let bytes = fs::read(path)?;
    let info = parse_pdf_bytes(&bytes)?;
    let selected: Vec<usize> = match opts.pages.as_deref() {
        Some(spec) => parse_index_filter(spec, info.page_count)?,
        None => (1..=info.page_count).collect(),
    };

    let mut md = String::new();
    let mut selected_pages = Vec::new();
    for page in &info.pages {
        if !selected.contains(&(page.page as usize)) {
            continue;
        }
        selected_pages.push(page.clone());
        md.push_str(&format!("## Page {}\n\n", page.page));
        if page.is_image_only {
            md.push_str("*(no extractable text — likely image/scanned page)*\n\n");
        } else {
            md.push_str(&page.text);
            md.push_str("\n\n");
            if !page.detected_tables.is_empty() {
                for (ti, tbl) in page.detected_tables.iter().enumerate() {
                    md.push_str(&format!("<!-- Heuristic Table {} -->\n", ti + 1));
                    md.push_str(&render_markdown_table(tbl));
                    md.push('\n');
                }
            }
        }
    }

    let (markdown, truncated, total_chars) =
        truncate_markdown(md.trim_end().to_string(), opts.max_chars);

    Ok(ReadResult {
        path: path.display().to_string(),
        format: DocFormat::Pdf,
        markdown,
        truncated,
        total_chars,
        data: serde_json::json!({
            "version": info.version,
            "page_count": info.page_count,
            "encrypted": info.encrypted,
            "metadata": info.metadata,
            "pages": selected_pages,
        }),
    })
}

/// Merge multiple PDF files into a single PDF document.
pub fn pdf_merge(inputs: &[PathBuf], output: &Path) -> Result<usize> {
    if inputs.is_empty() {
        return Err(DocError::InvalidArgument(
            "pdf merge requires at least one input file".into(),
        ));
    }

    let mut max_id = 1u32;
    let mut documents_pages: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut documents_objects: BTreeMap<ObjectId, Object> = BTreeMap::new();
    let mut document = Document::with_version("1.5");

    for (doc_idx, path) in inputs.iter().enumerate() {
        let mut doc = Document::load(path)
            .map_err(|e| DocError::Pdf(format!("failed to load '{}': {e}", path.display())))?;
        doc.renumber_objects_with(max_id);
        max_id = doc.max_id + 1;

        let mut first_page_id: Option<ObjectId> = None;
        for (_, object_id) in doc.get_pages() {
            if first_page_id.is_none() {
                first_page_id = Some(object_id);
            }
            if let Ok(obj) = doc.get_object(object_id) {
                documents_pages.insert(object_id, obj.to_owned());
            }
        }
        if let Some(pid) = first_page_id {
            let label = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("Document")
                .to_string();
            let _ = document.add_bookmark(Bookmark::new(label, [0.0, 0.0, 0.0], 0, pid), None);
        }
        documents_objects.extend(doc.objects);
        let _ = doc_idx;
    }

    let mut catalog_object: Option<(ObjectId, Object)> = None;
    let mut pages_object: Option<(ObjectId, Object)> = None;

    for (object_id, object) in documents_objects {
        match object.type_name().unwrap_or("") {
            "Catalog" => {
                catalog_object = Some((
                    if let Some((id, _)) = catalog_object {
                        id
                    } else {
                        object_id
                    },
                    object,
                ));
            }
            "Pages" => {
                if let Ok(dictionary) = object.as_dict() {
                    let mut dictionary = dictionary.clone();
                    if let Some((_, ref obj)) = pages_object {
                        if let Ok(old_dict) = obj.as_dict() {
                            dictionary.extend(old_dict);
                        }
                    }
                    pages_object = Some((
                        if let Some((id, _)) = pages_object {
                            id
                        } else {
                            object_id
                        },
                        Object::Dictionary(dictionary),
                    ));
                }
            }
            "Page" | "Outlines" | "Outline" => {}
            _ => {
                document.objects.insert(object_id, object);
            }
        }
    }

    let (pages_id, pages_obj) =
        pages_object.ok_or_else(|| DocError::Pdf("merged PDFs missing Pages root".into()))?;
    let (catalog_id, catalog_obj) =
        catalog_object.ok_or_else(|| DocError::Pdf("merged PDFs missing Catalog root".into()))?;

    let total_pages = documents_pages.len();
    for (object_id, object) in &documents_pages {
        if let Ok(dictionary) = object.as_dict() {
            let mut dictionary = dictionary.clone();
            dictionary.set("Parent", pages_id);
            document
                .objects
                .insert(*object_id, Object::Dictionary(dictionary));
        }
    }

    if let Ok(dictionary) = pages_obj.as_dict() {
        let mut dictionary = dictionary.clone();
        dictionary.set("Count", total_pages as u32);
        dictionary.set(
            "Kids",
            documents_pages
                .keys()
                .map(|id| Object::Reference(*id))
                .collect::<Vec<_>>(),
        );
        document
            .objects
            .insert(pages_id, Object::Dictionary(dictionary));
    }

    if let Ok(dictionary) = catalog_obj.as_dict() {
        let mut dictionary = dictionary.clone();
        dictionary.set("Pages", pages_id);
        dictionary.remove(b"Outlines");
        document
            .objects
            .insert(catalog_id, Object::Dictionary(dictionary));
    }

    document.trailer.set("Root", catalog_id);
    document.max_id = document.objects.len() as u32;
    document.renumber_objects();
    document.adjust_zero_pages();

    let mut out_bytes = Vec::new();
    document
        .save_to(&mut out_bytes)
        .map_err(|e| DocError::Pdf(e.to_string()))?;
    atomic_write_bytes(output, &out_bytes, false, |b| {
        parse_pdf_bytes(b)?;
        Ok(())
    })?;
    Ok(total_pages)
}

/// Extract selected 1-based pages (e.g. `"1-2,4"`) into a new PDF file.
pub fn pdf_extract_pages(input: &Path, page_spec: &str, output: &Path) -> Result<usize> {
    let mut doc = Document::load(input).map_err(|e| DocError::Pdf(e.to_string()))?;
    let total = doc.get_pages().len();
    let keep = parse_index_filter(page_spec, total)?;
    if keep.is_empty() {
        return Err(DocError::InvalidArgument(format!(
            "page range '{page_spec}' matched 0 pages (document has {total})"
        )));
    }
    let to_delete: Vec<u32> = (1..=total)
        .filter(|p| !keep.contains(p))
        .map(|p| p as u32)
        .collect();
    if !to_delete.is_empty() {
        doc.delete_pages(&to_delete);
        doc.prune_objects();
    }
    let mut out_bytes = Vec::new();
    doc.save_to(&mut out_bytes)
        .map_err(|e| DocError::Pdf(e.to_string()))?;
    atomic_write_bytes(output, &out_bytes, false, |b| {
        parse_pdf_bytes(b)?;
        Ok(())
    })?;
    Ok(keep.len())
}

/// Split a PDF into one single-page PDF per page inside `output_dir`.
pub fn pdf_split(input: &Path, output_dir: &Path) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(output_dir)?;
    let doc = Document::load(input).map_err(|e| DocError::Pdf(e.to_string()))?;
    let total = doc.get_pages().len();
    let stem = input.file_stem().and_then(|s| s.to_str()).unwrap_or("page");
    let mut outputs = Vec::with_capacity(total);
    for page in 1..=total {
        let out_path = output_dir.join(format!("{stem}_page_{page:03}.pdf"));
        pdf_extract_pages(input, &page.to_string(), &out_path)?;
        outputs.push(out_path);
    }
    Ok(outputs)
}
