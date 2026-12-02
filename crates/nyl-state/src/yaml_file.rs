//! Multi-document YAML file editing and atomic replacement helpers shared
//! by `record_source` and CLI resource editors.

use std::fs;
use std::io::Write as _;
use std::ops::Range;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
struct DocumentRange {
    content: Range<usize>,
    segment: Range<usize>,
}

/// Replace YAML document `document_index` (one-based) in `contents` after
/// confirming it still equals `expected`.
pub fn replace_document(
    contents: &str,
    document_index: usize,
    expected: &str,
    replacement: &str,
) -> Result<String, String> {
    let range = selected_range(contents, document_index, expected)?;
    let mut output = String::with_capacity(contents.len() - range.content.len() + replacement.len());
    output.push_str(&contents[..range.content.start]);
    output.push_str(replacement);
    output.push_str(&contents[range.content.end..]);
    Ok(output)
}

/// The byte offset in `contents` where document `document_index` (one-based)
/// starts, which must read `expected`.
pub fn document_start(contents: &str, document_index: usize, expected: &str) -> Result<usize, String> {
    Ok(selected_range(contents, document_index, expected)?.content.start)
}

/// Atomically replace `path` with `replacement` if its current contents equal
/// `expected`, refusing symlinks and preserving permissions.
pub fn atomic_replace(path: &Path, expected: &str, replacement: &str) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", path.display()))?;
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if metadata.file_type().is_symlink() {
        return Err(format!("Refusing to edit symlink {}", path.display()));
    }
    if fs::read_to_string(path).map_err(|error| error.to_string())? != expected {
        return Err(format!(
            "{} changed while it was being edited; refusing to overwrite it",
            path.display()
        ));
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temporary
        .as_file()
        .set_permissions(metadata.permissions())
        .map_err(|error| error.to_string())?;
    temporary
        .write_all(replacement.as_bytes())
        .map_err(|error| error.to_string())?;
    temporary.as_file().sync_all().map_err(|error| error.to_string())?;
    temporary
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.error.to_string())
}

/// Parse a YAML document into `serde_json::Value` with Kubernetes-compatible
/// legacy octal integer support.
pub fn parse_yaml_value(input: &str) -> Result<serde_json::Value, serde_saphyr::DeserializeError> {
    serde_saphyr::from_str_with_options(input, serde_saphyr::options! { legacy_octal_numbers: true })
}

/// Serialize data to YAML while preserving string contents through a parse roundtrip.
pub fn serialize_yaml_document<T: serde::Serialize>(value: &T) -> Result<String, serde_saphyr::SerializeError> {
    serde_saphyr::to_string_with_options(value, serde_saphyr::ser_options! { prefer_block_scalars: false })
}

fn selected_range(contents: &str, document_index: usize, expected: &str) -> Result<DocumentRange, String> {
    let ranges = document_ranges(contents);
    let range = document_index
        .checked_sub(1)
        .and_then(|index| ranges.get(index))
        .ok_or_else(|| format!("YAML document {document_index} no longer exists"))?;
    if &contents[range.content.clone()] != expected {
        return Err(format!(
            "YAML document {document_index} changed while it was being edited"
        ));
    }
    Ok(range.clone())
}

fn document_ranges(contents: &str) -> Vec<DocumentRange> {
    let mut ranges = Vec::new();
    let mut content_start = 0;
    let mut segment_start = 0;
    let mut offset = 0;

    for line in contents.split_inclusive('\n') {
        if is_document_marker(line) {
            if offset > content_start {
                ranges.push(DocumentRange {
                    content: content_start..offset,
                    segment: segment_start..offset,
                });
            }
            segment_start = offset;
            content_start = offset + line.len();
        }
        offset += line.len();
    }
    if content_start < contents.len() {
        ranges.push(DocumentRange {
            content: content_start..contents.len(),
            segment: segment_start..contents.len(),
        });
    }
    ranges
}

fn is_document_marker(line: &str) -> bool {
    if line.starts_with([' ', '\t']) {
        return false;
    }
    let line = line.trim_end_matches(['\r', '\n']).trim_end();
    ["---", "..."].into_iter().any(|marker| {
        line == marker
            || line
                .strip_prefix(marker)
                .is_some_and(|tail| tail.starts_with([' ', '#']))
    })
}
