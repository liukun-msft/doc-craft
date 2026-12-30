use crate::error::{DocError, Result};
use quick_xml::events::Event;
use quick_xml::Reader;
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use zip::ZipArchive;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Limits protecting against zip bombs and pathological OOXML archives.
#[derive(Debug, Clone, Copy)]
pub struct ZipLimits {
    pub max_entry_bytes: u64,
    pub max_total_bytes: u64,
    pub max_entries: usize,
    pub max_compression_ratio: f64,
    pub max_xml_depth: usize,
}

impl Default for ZipLimits {
    fn default() -> Self {
        Self {
            max_entry_bytes: 50 * 1024 * 1024,  // 50 MiB
            max_total_bytes: 200 * 1024 * 1024, // 200 MiB
            max_entries: 10_000,
            max_compression_ratio: 150.0,
            max_xml_depth: 128,
        }
    }
}

/// Validate an OOXML ZIP archive against zip-bomb limits and path traversal.
pub fn validate_zip_archive<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    limits: ZipLimits,
) -> Result<u64> {
    if archive.len() > limits.max_entries {
        return Err(DocError::SecurityLimit(format!(
            "ZIP contains {} entries (limit {})",
            archive.len(),
            limits.max_entries
        )));
    }
    let mut total_uncompressed: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive.by_index_raw(i)?;
        let name = entry.name();
        if name.contains("..") || name.starts_with('/') || name.starts_with('\\') {
            return Err(DocError::SecurityLimit(format!(
                "unsafe ZIP entry path '{name}'"
            )));
        }
        let size = entry.size();
        if size > limits.max_entry_bytes {
            return Err(DocError::SecurityLimit(format!(
                "ZIP entry '{name}' uncompressed size {size} exceeds limit {}",
                limits.max_entry_bytes
            )));
        }
        let compressed = entry.compressed_size();
        if compressed > 0 && size > 1024 * 1024 {
            let ratio = size as f64 / compressed as f64;
            if ratio > limits.max_compression_ratio {
                return Err(DocError::SecurityLimit(format!(
                    "ZIP entry '{name}' compression ratio {ratio:.1}x exceeds limit {:.1}x",
                    limits.max_compression_ratio
                )));
            }
        }
        total_uncompressed = total_uncompressed.saturating_add(size);
        if total_uncompressed > limits.max_total_bytes {
            return Err(DocError::SecurityLimit(format!(
                "ZIP total uncompressed size {total_uncompressed} exceeds limit {}",
                limits.max_total_bytes
            )));
        }
    }
    Ok(total_uncompressed)
}

/// Read a single entry from a ZIP archive while strictly capping bytes actually decompressed.
pub fn read_zip_entry_limited<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limits: ZipLimits,
) -> Result<Vec<u8>> {
    let entry = archive.by_name(name)?;
    if entry.size() > limits.max_entry_bytes {
        return Err(DocError::SecurityLimit(format!(
            "ZIP entry '{name}' exceeds max entry size {}",
            limits.max_entry_bytes
        )));
    }
    let mut buf = Vec::with_capacity((entry.size().min(1024 * 1024)) as usize);
    let mut limited = entry.take(limits.max_entry_bytes + 1);
    limited.read_to_end(&mut buf)?;
    if buf.len() as u64 > limits.max_entry_bytes {
        return Err(DocError::SecurityLimit(format!(
            "ZIP entry '{name}' decompressed beyond limit {}",
            limits.max_entry_bytes
        )));
    }
    Ok(buf)
}

/// Read a UTF-8 XML entry and enforce maximum XML nesting depth.
pub fn read_zip_xml_string<R: Read + std::io::Seek>(
    archive: &mut ZipArchive<R>,
    name: &str,
    limits: ZipLimits,
) -> Result<String> {
    let bytes = read_zip_entry_limited(archive, name, limits)?;
    check_xml_depth(&bytes, limits.max_xml_depth)?;
    String::from_utf8(bytes).map_err(|e| DocError::Xml(format!("invalid UTF-8 in '{name}': {e}")))
}

/// Check that an XML document does not exceed the allowed nesting depth.
pub fn check_xml_depth(bytes: &[u8], max_depth: usize) -> Result<()> {
    let mut reader = Reader::from_reader(Cursor::new(bytes));
    let mut buf = Vec::new();
    let mut depth: usize = 0;
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(_)) => {
                depth += 1;
                if depth > max_depth {
                    return Err(DocError::SecurityLimit(format!(
                        "XML nesting depth exceeds limit {max_depth}"
                    )));
                }
            }
            Ok(Event::End(_)) => {
                depth = depth.saturating_sub(1);
            }
            Ok(Event::Eof) => break,
            Err(e) => {
                return Err(DocError::Xml(format!(
                    "XML syntax error at byte {}: {e}",
                    reader.buffer_position()
                )));
            }
            _ => {}
        }
        buf.clear();
    }
    Ok(())
}

/// Atomically write bytes to `target` using a sibling temp file + validation hook + rename.
/// On Windows, `fs::rename` does not overwrite an existing file atomically across all cases,
/// so we handle replacement cleanly and clean up the temporary file on any failure.
pub fn atomic_write_bytes<F>(target: &Path, bytes: &[u8], dry_run: bool, validator: F) -> Result<()>
where
    F: FnOnce(&[u8]) -> Result<()>,
{
    validator(bytes)?;
    if dry_run {
        return Ok(());
    }
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let tmp_path = temp_sibling_path(target);
    if let Err(e) = fs::write(&tmp_path, bytes) {
        let _ = fs::remove_file(&tmp_path);
        return Err(e.into());
    }

    let replace_res = replace_file(&tmp_path, target);
    if let Err(e) = replace_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }
    Ok(())
}

fn temp_sibling_path(target: &Path) -> PathBuf {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let stem = target.file_name().and_then(|s| s.to_str()).unwrap_or("doc");
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    parent.join(format!(".{stem}.doc-craft-tmp-{pid}-{seq}"))
}

fn replace_file(tmp: &Path, target: &Path) -> Result<()> {
    match fs::rename(tmp, target) {
        Ok(()) => Ok(()),
        Err(first_err) => {
            // On Windows, renaming over an existing file fails with AlreadyExists/PermissionDenied.
            if target.exists() {
                let backup = temp_sibling_path(target).with_extension("bak");
                fs::rename(target, &backup)?;
                match fs::rename(tmp, target) {
                    Ok(()) => {
                        let _ = fs::remove_file(&backup);
                        Ok(())
                    }
                    Err(e) => {
                        let _ = fs::rename(&backup, target);
                        Err(e.into())
                    }
                }
            } else {
                Err(first_err.into())
            }
        }
    }
}
