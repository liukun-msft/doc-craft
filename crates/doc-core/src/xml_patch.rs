use crate::error::{DocError, Result};
use crate::security::{read_zip_entry_limited, validate_zip_archive, ZipLimits};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::collections::HashMap;
use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// Escape special XML characters for text content.
pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Extract template placeholders like `{{client_name}}`, `[TBD]`, `[TODO]` from text.
pub fn find_placeholders(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
            if let Some(end_rel) = text[i + 2..].find("}}") {
                let candidate = &text[i..i + 2 + end_rel + 2];
                if candidate.len() <= 120 && !candidate.contains('\n') {
                    if !found.iter().any(|x| x == candidate) {
                        found.push(candidate.to_string());
                    }
                    i += 2 + end_rel + 2;
                    continue;
                }
            }
        }
        for marker in ["[TBD]", "[TODO]", "[PLACEHOLDER]", "[INSERT"] {
            if bytes.len() >= i + marker.len()
                && bytes[i..i + marker.len()].eq_ignore_ascii_case(marker.as_bytes())
            {
                let end = if marker == "[INSERT" {
                    text[i..]
                        .find(']')
                        .map(|p| i + p + 1)
                        .unwrap_or(i + marker.len())
                } else {
                    i + marker.len()
                };
                let slice = &text[i..end];
                if !found.iter().any(|x| x == slice) {
                    found.push(slice.to_string());
                }
                i = end;
                break;
            }
        }
        if i < bytes.len() {
            let ch = text[i..].chars().next().unwrap_or(' ');
            i += ch.len_utf8();
        }
    }
    found
}

/// Repack an existing OOXML ZIP archive while replacing or adding entries in `overrides`.
/// Unmodified entries are copied cleanly without altering their XML or binary content.
pub fn repack_zip_with_overrides(
    original_bytes: &[u8],
    overrides: &HashMap<String, Vec<u8>>,
    limits: ZipLimits,
) -> Result<Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(original_bytes))?;
    validate_zip_archive(&mut archive, limits)?;

    let mut out_buf = Cursor::new(Vec::with_capacity(original_bytes.len()));
    let mut writer = ZipWriter::new(&mut out_buf);
    let mut written = std::collections::HashSet::new();

    for i in 0..archive.len() {
        let name = {
            let entry = archive.by_index_raw(i)?;
            entry.name().to_string()
        };
        if name.ends_with('/') {
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.add_directory(&name, opts)?;
            written.insert(name);
            continue;
        }
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        if let Some(new_data) = overrides.get(&name) {
            writer.start_file(&name, opts)?;
            writer.write_all(new_data)?;
        } else {
            let data = read_zip_entry_limited(&mut archive, &name, limits)?;
            writer.start_file(&name, opts)?;
            writer.write_all(&data)?;
        }
        written.insert(name);
    }

    for (name, data) in overrides {
        if !written.contains(name) {
            let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
            writer.start_file(name, opts)?;
            writer.write_all(data)?;
        }
    }

    writer.finish()?;
    Ok(out_buf.into_inner())
}

/// A single `<w:t>` or `<a:t>` element located inside a paragraph XML string.
#[derive(Debug, Clone)]
struct TextNodeSpan {
    /// Byte offset of `<w:t ...>` open tag start.
    open_start: usize,
    /// Byte offset immediately after `>` of `<w:t ...>`.
    text_start: usize,
    /// Byte offset of `</w:t>` start.
    text_end: usize,
    /// Decoded UTF-8 text content.
    text: String,
    /// Whether `<w:t ...>` already carries `xml:space="preserve"`.
    has_space_preserve: bool,
}

/// Surgically replace text patterns inside XML paragraphs (`p_tag` = `"w:p"` or `"a:p"`,
/// `t_tag` = `"w:t"` or `"a:t"`), healing split runs (`<w:r>` / `<a:r>`).
///
/// When a pattern like `{{client_name}}` spans multiple `<w:r><w:t>` runs, the replacement
/// text is written into the FIRST matched run (preserving its `<w:rPr>` formatting) and the
/// consumed characters in subsequent runs are cleared — leaving all surrounding XML intact.
pub fn replace_across_runs(
    xml: &str,
    p_tag: &str,
    t_tag: &str,
    replacements: &[(String, String)],
) -> Result<(String, usize)> {
    if replacements.is_empty() {
        return Ok((xml.to_string(), 0));
    }

    let paragraphs = locate_paragraph_text_nodes(xml, p_tag, t_tag)?;
    let mut byte_edits: Vec<(usize, usize, String)> = Vec::new();
    let mut total_replacements = 0usize;

    for nodes in paragraphs {
        if nodes.is_empty() {
            continue;
        }
        let mut node_texts: Vec<String> = nodes.iter().map(|n| n.text.clone()).collect();
        let mut para_changed = false;

        for (needle, replacement) in replacements {
            if needle.is_empty() {
                continue;
            }
            loop {
                // Reconstruct paragraph text & char->(node_idx, char_idx_in_node) map
                let mut full = String::new();
                let mut char_map: Vec<(usize, usize)> = Vec::new();
                for (ni, nt) in node_texts.iter().enumerate() {
                    for (ci, ch) in nt.chars().enumerate() {
                        full.push(ch);
                        char_map.push((ni, ci));
                    }
                }
                let Some(byte_pos) = full.find(needle.as_str()) else {
                    break;
                };
                let start_char = full[..byte_pos].chars().count();
                let needle_chars = needle.chars().count();
                let end_char = start_char + needle_chars;
                if start_char >= char_map.len() || end_char == 0 || end_char > char_map.len() {
                    break;
                }

                let (first_node, first_ci) = char_map[start_char];
                let (last_node, last_ci) = char_map[end_char - 1];

                if first_node == last_node {
                    let s = &node_texts[first_node];
                    let b0 = char_to_byte(s, first_ci);
                    let b1 = char_to_byte(s, last_ci + 1);
                    let mut updated = String::with_capacity(s.len() + replacement.len());
                    updated.push_str(&s[..b0]);
                    updated.push_str(replacement);
                    updated.push_str(&s[b1..]);
                    node_texts[first_node] = updated;
                } else {
                    // First run keeps its prefix + replacement (preserving first run's rPr!)
                    let first_s = &node_texts[first_node];
                    let b0 = char_to_byte(first_s, first_ci);
                    let mut new_first = String::with_capacity(b0 + replacement.len());
                    new_first.push_str(&first_s[..b0]);
                    new_first.push_str(replacement);
                    node_texts[first_node] = new_first;

                    // Middle runs are fully consumed
                    for mid in &mut node_texts[first_node + 1..last_node] {
                        mid.clear();
                    }

                    // Last run keeps only its unmatched suffix
                    let last_s = &node_texts[last_node];
                    let b1 = char_to_byte(last_s, last_ci + 1);
                    node_texts[last_node] = last_s[b1..].to_string();
                }

                total_replacements += 1;
                para_changed = true;

                // Prevent infinite loop when replacement contains needle
                if replacement.contains(needle.as_str()) {
                    break;
                }
            }
        }

        if para_changed {
            for (node, new_text) in nodes.iter().zip(node_texts.iter()) {
                if new_text != &node.text {
                    let needs_preserve = !node.has_space_preserve
                        && (new_text.starts_with(' ') || new_text.ends_with(' '));
                    let escaped = xml_escape(new_text);
                    if needs_preserve {
                        // Insert xml:space="preserve" inside the opening tag
                        let open_tag = &xml[node.open_start..node.text_start];
                        let patched_open = if let Some(prefix) = open_tag.strip_suffix('>') {
                            format!(r#"{prefix} xml:space="preserve">"#)
                        } else {
                            open_tag.to_string()
                        };
                        byte_edits.push((
                            node.open_start,
                            node.text_end,
                            format!("{patched_open}{escaped}"),
                        ));
                    } else {
                        byte_edits.push((node.text_start, node.text_end, escaped));
                    }
                }
            }
        }
    }

    if byte_edits.is_empty() {
        return Ok((xml.to_string(), 0));
    }

    // Apply edits from back to front so earlier byte offsets stay valid
    byte_edits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = xml.to_string();
    for (start, end, replacement) in byte_edits {
        out.replace_range(start..end, &replacement);
    }
    Ok((out, total_replacements))
}

/// Replace the entire text of the Nth paragraph (0-based) in an XML part,
/// putting the new text into its first text run and clearing subsequent runs.
pub fn replace_paragraph_by_index(
    xml: &str,
    p_tag: &str,
    t_tag: &str,
    target_index: usize,
    new_text: &str,
) -> Result<(String, bool)> {
    let paragraphs = locate_paragraph_text_nodes(xml, p_tag, t_tag)?;
    let Some(nodes) = paragraphs.get(target_index) else {
        return Ok((xml.to_string(), false));
    };
    if nodes.is_empty() {
        return Ok((xml.to_string(), false));
    }

    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    for (idx, node) in nodes.iter().enumerate() {
        let replacement = if idx == 0 { new_text } else { "" };
        let needs_preserve = !node.has_space_preserve
            && (replacement.starts_with(' ') || replacement.ends_with(' '));
        let escaped = xml_escape(replacement);
        if needs_preserve {
            let open_tag = &xml[node.open_start..node.text_start];
            let patched_open = if let Some(prefix) = open_tag.strip_suffix('>') {
                format!(r#"{prefix} xml:space="preserve">"#)
            } else {
                open_tag.to_string()
            };
            edits.push((
                node.open_start,
                node.text_end,
                format!("{patched_open}{escaped}"),
            ));
        } else {
            edits.push((node.text_start, node.text_end, escaped));
        }
    }

    edits.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = xml.to_string();
    for (start, end, repl) in edits {
        out.replace_range(start..end, &repl);
    }
    Ok((out, true))
}

fn locate_paragraph_text_nodes(
    xml: &str,
    p_tag: &str,
    t_tag: &str,
) -> Result<Vec<Vec<TextNodeSpan>>> {
    let mut reader = Reader::from_str(xml);
    let mut buf = Vec::new();
    let mut paragraphs: Vec<Vec<TextNodeSpan>> = Vec::new();
    let mut in_para_depth = 0usize;
    let mut current_para: Vec<TextNodeSpan> = Vec::new();

    let mut in_t: Option<(usize, usize, bool, String)> = None;

    loop {
        let pos_before = reader.buffer_position() as usize;
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => {
                let pos_after = reader.buffer_position() as usize;
                let qname = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if qname == p_tag {
                    in_para_depth += 1;
                    if in_para_depth == 1 {
                        current_para = Vec::new();
                    }
                } else if in_para_depth > 0 && qname == t_tag {
                    let has_space = e
                        .attributes()
                        .flatten()
                        .any(|a| a.key.as_ref() == b"xml:space" && a.value.as_ref() == b"preserve");
                    in_t = Some((pos_before, pos_after, has_space, String::new()));
                }
            }
            Ok(Event::Text(t)) => {
                if let Some((_, _, _, ref mut acc)) = in_t {
                    let decoded = t
                        .unescape()
                        .map_err(|e| DocError::Xml(format!("XML unescape error: {e}")))?;
                    acc.push_str(&decoded);
                }
            }
            Ok(Event::End(e)) => {
                let qname = String::from_utf8_lossy(e.name().as_ref()).to_string();
                if qname == t_tag {
                    if let Some((open_start, text_start, has_space_preserve, text)) = in_t.take() {
                        current_para.push(TextNodeSpan {
                            open_start,
                            text_start,
                            text_end: pos_before,
                            text,
                            has_space_preserve,
                        });
                    }
                } else if qname == p_tag && in_para_depth > 0 {
                    in_para_depth -= 1;
                    if in_para_depth == 0 {
                        paragraphs.push(std::mem::take(&mut current_para));
                    }
                }
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(DocError::Xml(format!(
                    "XML parse error at byte {pos_before}: {e}"
                )))
            }
            _ => {}
        }
        buf.clear();
    }

    Ok(paragraphs)
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}
