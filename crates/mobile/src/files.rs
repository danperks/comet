//! Workspace file browsing helpers the desktop explorer resolves in Rust:
//! the themed file/folder icon for an entry and syntax highlighting for a
//! file preview. The browsing itself goes over the generic host-RPC bridge
//! with the desktop's own workspace-file methods.

use crate::layout::display::ColorRole;
use crate::layout::file_icons;
use crate::layout::markdown::syntax_color;

/// One highlighted run of a preview, in UTF-16 code units of the source.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CodeSpan {
    pub start: u32,
    pub length: u32,
    pub color: ColorRole,
}

/// Bundled icon asset for a workspace entry (`fileicon-files-rust`,
/// `fileicon-folders-folder-src`), resolved like the desktop tree.
#[uniffi::export]
pub fn workspace_icon_asset(path: String, is_directory: bool) -> String {
    if is_directory {
        file_icons::folder_icon_asset(&path)
    } else {
        file_icons::file_icon_asset(&path)
    }
}

/// Syntax spans for a file preview, by its path (desktop's highlighter and
/// language detection). Empty for unknown languages or oversized sources;
/// plain text is painted as code text.
#[uniffi::export]
pub fn highlight_workspace_file(source: String, path: String) -> Vec<CodeSpan> {
    let Ok(doc) = zeron_syntax::highlight(zeron_syntax::HighlightRequest {
        source: &source,
        path: Some(&path),
        fence_tag: None,
    }) else {
        return Vec::new();
    };
    let mut absolute = Vec::new();
    let mut line_start = 0usize;
    for (i, line) in doc.lines.iter().enumerate() {
        if i > 0 {
            line_start = source[line_start..]
                .find('\n')
                .map_or(source.len(), |n| line_start + n + 1);
        }
        for span in line {
            let (start, end) = (line_start + span.range.start, line_start + span.range.end);
            if end <= source.len() && start < end {
                absolute.push((start, end, syntax_color(span.kind)));
            }
        }
    }
    absolute.sort_by_key(|(start, end, _)| (*start, std::cmp::Reverse(*end)));
    to_utf16_spans(&source, absolute)
}

/// Byte ranges (sorted, outer captures first) → non-overlapping UTF-16 runs.
fn to_utf16_spans(source: &str, spans: Vec<(usize, usize, ColorRole)>) -> Vec<CodeSpan> {
    let mut out = Vec::with_capacity(spans.len());
    let mut byte = 0usize;
    let mut unit = 0u32;
    let advance = |to: usize, byte: &mut usize, unit: &mut u32| {
        *unit += source[*byte..to].encode_utf16().count() as u32;
        *byte = to;
    };
    let mut covered = 0usize;
    for (start, end, color) in spans {
        if start < covered || !source.is_char_boundary(start) || !source.is_char_boundary(end) {
            continue;
        }
        advance(start, &mut byte, &mut unit);
        let begin = unit;
        advance(end, &mut byte, &mut unit);
        out.push(CodeSpan {
            start: begin,
            length: unit - begin,
            color,
        });
        covered = end;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_resolve_files_and_folders() {
        assert_eq!(
            workspace_icon_asset("src/lib.rs".into(), false),
            "fileicon-files-rust"
        );
        assert!(workspace_icon_asset("src".into(), true).starts_with("fileicon-folders-"));
        assert!(
            workspace_icon_asset("zzz-unnamed".into(), true).starts_with("fileicon-folders-folder")
        );
    }

    #[test]
    fn spans_are_utf16_and_disjoint() {
        let source = "// é\nfn main() {}\n".to_owned();
        let spans = highlight_workspace_file(source.clone(), "main.rs".into());
        assert!(!spans.is_empty());
        let units: Vec<u16> = source.encode_utf16().collect();
        let mut end = 0;
        for span in &spans {
            assert!(span.start >= end, "{spans:?}");
            end = span.start + span.length;
            assert!(end as usize <= units.len());
        }
        let comment = spans
            .iter()
            .find(|s| s.color == ColorRole::SyntaxComment)
            .unwrap();
        assert_eq!((comment.start, comment.length), (0, 4));
        let keyword = spans
            .iter()
            .find(|s| s.color == ColorRole::SyntaxKeyword)
            .unwrap();
        assert_eq!(
            String::from_utf16(&units[keyword.start as usize..end.min(keyword.start + 2) as usize])
                .unwrap(),
            "fn"
        );
    }

    #[test]
    fn unknown_languages_have_no_spans() {
        assert!(highlight_workspace_file("hello".into(), "notes.unknownext".into()).is_empty());
    }
}
