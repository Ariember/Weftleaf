use similar::{Algorithm, DiffOp, capture_diff_slices};
use weftleaf_core::{LineEnding, decode_utf8_document};

/// Outcome of lossless client-side 3-way Markdown merge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeOutcome {
    Merged(Vec<u8>),
    Conflict { reason: String },
}

/// Outcome of attempting to auto-compose a concurrent rename and content edit on the same `source_id`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameEditComposition {
    pub path: String,
    pub blob_id: String,
    pub byte_length: u64,
}

/// Attempts to auto-compose when one side only renamed the object and the other side only edited
/// its content (same `source_id`). Returns `None` if both sides changed path or both changed content.
#[allow(clippy::too_many_arguments)]
pub fn try_compose_rename_and_edit(
    base_path: &str,
    base_blob_id: &str,
    local_path: &str,
    local_blob_id: &str,
    local_byte_length: u64,
    remote_path: &str,
    remote_blob_id: &str,
    remote_byte_length: u64,
) -> Option<RenameEditComposition> {
    let local_renamed = local_path != base_path;
    let local_edited = local_blob_id != base_blob_id;
    let remote_renamed = remote_path != base_path;
    let remote_edited = remote_blob_id != base_blob_id;

    if local_renamed && !local_edited && !remote_renamed && remote_edited {
        return Some(RenameEditComposition {
            path: local_path.to_string(),
            blob_id: remote_blob_id.to_string(),
            byte_length: remote_byte_length,
        });
    }
    if !local_renamed && local_edited && remote_renamed && !remote_edited {
        return Some(RenameEditComposition {
            path: remote_path.to_string(),
            blob_id: local_blob_id.to_string(),
            byte_length: local_byte_length,
        });
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ParsedText<'a> {
    has_bom: bool,
    line_ending: LineEnding,
    trailing_newline: bool,
    body: &'a str,
}

fn parse_strict_text(bytes: &[u8]) -> Result<ParsedText<'_>, String> {
    let decoded = decode_utf8_document(bytes).map_err(|err| err.message)?;
    if decoded.encoding.line_ending == LineEnding::Mixed {
        return Err("mixed line endings cannot be safely auto-merged".to_string());
    }
    let text = std::str::from_utf8(bytes).map_err(|err| format!("invalid utf-8: {err}"))?;
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    Ok(ParsedText {
        has_bom: decoded.encoding.has_utf8_bom,
        line_ending: decoded.encoding.line_ending,
        trailing_newline: decoded.encoding.trailing_newline,
        body,
    })
}

fn split_normalized_lines(body: &str) -> Vec<&str> {
    if body.is_empty() {
        return Vec::new();
    }
    let trimmed = body
        .strip_suffix("\r\n")
        .or_else(|| body.strip_suffix('\n'))
        .unwrap_or(body);
    trimmed
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect()
}

fn pick_consistent_style<T: Copy + Eq>(
    base: T,
    local: T,
    remote: T,
    label: &str,
) -> Result<T, String> {
    if local == remote {
        Ok(local)
    } else if local == base {
        Ok(remote)
    } else if remote == base {
        Ok(local)
    } else {
        Err(format!(
            "conflicting {label} styles between local and remote"
        ))
    }
}

fn pick_line_ending(
    base: LineEnding,
    local: LineEnding,
    remote: LineEnding,
) -> Result<LineEnding, String> {
    // Treat `None` (single-line file) as compatible with either LF or CRLF when the other side introduces newlines.
    let eff = |candidate: LineEnding, fallback: LineEnding| -> LineEnding {
        if candidate == LineEnding::None {
            fallback
        } else {
            candidate
        }
    };
    let l = eff(local, base);
    let r = eff(remote, base);
    if l == r {
        Ok(l)
    } else if l == LineEnding::None {
        Ok(r)
    } else if r == LineEnding::None {
        Ok(l)
    } else if l == base {
        Ok(r)
    } else if r == base {
        Ok(l)
    } else {
        Err("conflicting line ending styles (LF vs CRLF)".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Hunk<'a> {
    old_start: usize,
    old_end: usize,
    replacement: Vec<&'a str>,
}

fn extract_hunks<'a>(base: &[&'a str], target: &[&'a str]) -> Vec<Hunk<'a>> {
    let ops = capture_diff_slices(Algorithm::Myers, base, target);
    let mut hunks = Vec::new();
    for op in ops {
        match op {
            DiffOp::Equal { .. } => {}
            DiffOp::Delete {
                old_index, old_len, ..
            } => {
                hunks.push(Hunk {
                    old_start: old_index,
                    old_end: old_index + old_len,
                    replacement: Vec::new(),
                });
            }
            DiffOp::Insert {
                old_index,
                new_index,
                new_len,
            } => {
                hunks.push(Hunk {
                    old_start: old_index,
                    old_end: old_index,
                    replacement: target[new_index..new_index + new_len].to_vec(),
                });
            }
            DiffOp::Replace {
                old_index,
                old_len,
                new_index,
                new_len,
            } => {
                hunks.push(Hunk {
                    old_start: old_index,
                    old_end: old_index + old_len,
                    replacement: target[new_index..new_index + new_len].to_vec(),
                });
            }
        }
    }
    hunks
}

fn hunks_overlap(a: &Hunk<'_>, b: &Hunk<'_>) -> bool {
    // Pure insertions at the exact same point overlap.
    if a.old_start == a.old_end && b.old_start == b.old_end {
        return a.old_start == b.old_start;
    }
    if a.old_start == a.old_end {
        return a.old_start >= b.old_start && a.old_start <= b.old_end;
    }
    if b.old_start == b.old_end {
        return b.old_start >= a.old_start && b.old_start <= a.old_end;
    }
    a.old_start < b.old_end && b.old_start < a.old_end
}

/// Performs lossless line-level 3-way merge of Markdown UTF-8 bytes using a real ancestor.
///
/// Guarantees:
/// - Refuses invalid UTF-8 or mixed line endings on any input.
/// - Refuses conflicting BOM / line-ending / trailing-newline mutations.
/// - Auto-merges non-overlapping edits (and identical overlapping edits) while preserving exact
///   UTF-8 BOM, LF/CRLF, and trailing-newline semantics.
/// - Returns `MergeOutcome::Conflict` on any overlapping divergent edit rather than guessing.
pub fn three_way_merge_markdown(ancestor: &[u8], local: &[u8], remote: &[u8]) -> MergeOutcome {
    if local == remote {
        return MergeOutcome::Merged(local.to_vec());
    }
    if local == ancestor {
        return MergeOutcome::Merged(remote.to_vec());
    }
    if remote == ancestor {
        return MergeOutcome::Merged(local.to_vec());
    }

    let base_parsed = match parse_strict_text(ancestor) {
        Ok(p) => p,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };
    let local_parsed = match parse_strict_text(local) {
        Ok(p) => p,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };
    let remote_parsed = match parse_strict_text(remote) {
        Ok(p) => p,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };

    let out_bom = match pick_consistent_style(
        base_parsed.has_bom,
        local_parsed.has_bom,
        remote_parsed.has_bom,
        "UTF-8 BOM",
    ) {
        Ok(v) => v,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };

    let out_eol = match pick_line_ending(
        base_parsed.line_ending,
        local_parsed.line_ending,
        remote_parsed.line_ending,
    ) {
        Ok(v) => v,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };

    let out_trailing_nl = match pick_consistent_style(
        base_parsed.trailing_newline,
        local_parsed.trailing_newline,
        remote_parsed.trailing_newline,
        "trailing newline",
    ) {
        Ok(v) => v,
        Err(reason) => return MergeOutcome::Conflict { reason },
    };

    let base_lines = split_normalized_lines(base_parsed.body);
    let local_lines = split_normalized_lines(local_parsed.body);
    let remote_lines = split_normalized_lines(remote_parsed.body);

    let local_hunks = extract_hunks(&base_lines, &local_lines);
    let remote_hunks = extract_hunks(&base_lines, &remote_lines);

    let mut merged_lines: Vec<&str> = Vec::with_capacity(base_lines.len() + 8);
    let mut base_pos = 0usize;
    let mut li = 0usize;
    let mut ri = 0usize;

    while li < local_hunks.len() || ri < remote_hunks.len() {
        match (local_hunks.get(li), remote_hunks.get(ri)) {
            (Some(lh), Some(rh)) => {
                if hunks_overlap(lh, rh) {
                    if lh == rh {
                        merged_lines.extend_from_slice(&base_lines[base_pos..lh.old_start]);
                        merged_lines.extend_from_slice(&lh.replacement);
                        base_pos = lh.old_end;
                        li += 1;
                        ri += 1;
                    } else {
                        return MergeOutcome::Conflict {
                            reason: format!(
                                "overlapping edits around line {}",
                                lh.old_start.min(rh.old_start) + 1
                            ),
                        };
                    }
                } else if lh.old_end <= rh.old_start {
                    merged_lines.extend_from_slice(&base_lines[base_pos..lh.old_start]);
                    merged_lines.extend_from_slice(&lh.replacement);
                    base_pos = lh.old_end;
                    li += 1;
                } else {
                    merged_lines.extend_from_slice(&base_lines[base_pos..rh.old_start]);
                    merged_lines.extend_from_slice(&rh.replacement);
                    base_pos = rh.old_end;
                    ri += 1;
                }
            }
            (Some(lh), None) => {
                merged_lines.extend_from_slice(&base_lines[base_pos..lh.old_start]);
                merged_lines.extend_from_slice(&lh.replacement);
                base_pos = lh.old_end;
                li += 1;
            }
            (None, Some(rh)) => {
                merged_lines.extend_from_slice(&base_lines[base_pos..rh.old_start]);
                merged_lines.extend_from_slice(&rh.replacement);
                base_pos = rh.old_end;
                ri += 1;
            }
            (None, None) => break,
        }
    }

    if base_pos < base_lines.len() {
        merged_lines.extend_from_slice(&base_lines[base_pos..]);
    }

    let eol_str = match out_eol {
        LineEnding::Crlf => "\r\n",
        LineEnding::Lf | LineEnding::None => "\n",
        LineEnding::Mixed => {
            return MergeOutcome::Conflict {
                reason: "mixed line endings".to_string(),
            };
        }
    };

    let mut out = Vec::with_capacity(local.len().max(remote.len()) + 16);
    if out_bom {
        out.extend_from_slice(b"\xEF\xBB\xBF");
    }
    if !merged_lines.is_empty() {
        for (idx, line) in merged_lines.iter().enumerate() {
            if idx > 0 {
                out.extend_from_slice(eol_str.as_bytes());
            }
            out.extend_from_slice(line.as_bytes());
        }
        if out_trailing_nl {
            out.extend_from_slice(eol_str.as_bytes());
        }
    }

    MergeOutcome::Merged(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_non_overlapping_cjk_edits_preserving_bom_crlf_and_no_trailing_newline() {
        let base = "\u{feff}# 笺织标题\r\n第一段正文\r\n第二段正文\r\n结尾无换行".as_bytes();
        let local =
            "\u{feff}# 笺织标题（电脑改）\r\n第一段正文\r\n第二段正文\r\n结尾无换行".as_bytes();
        let remote =
            "\u{feff}# 笺织标题\r\n第一段正文\r\n第二段正文（手机改）\r\n结尾无换行".as_bytes();

        let merged = three_way_merge_markdown(base, local, remote);
        let expected =
            "\u{feff}# 笺织标题（电脑改）\r\n第一段正文\r\n第二段正文（手机改）\r\n结尾无换行"
                .as_bytes()
                .to_vec();
        assert_eq!(merged, MergeOutcome::Merged(expected));
    }

    #[test]
    fn rejects_overlapping_edits_as_conflict() {
        let base = b"line 1\nline 2\nline 3\n";
        let local = b"line 1\nlocal 2\nline 3\n";
        let remote = b"line 1\nremote 2\nline 3\n";
        assert!(matches!(
            three_way_merge_markdown(base, local, remote),
            MergeOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn refuses_mixed_line_endings() {
        let base = b"a\r\nb\nc\n";
        let local = b"a1\r\nb\nc\n";
        let remote = b"a\r\nb\nc1\n";
        assert!(matches!(
            three_way_merge_markdown(base, local, remote),
            MergeOutcome::Conflict { .. }
        ));
    }

    #[test]
    fn composes_rename_and_edit_on_same_source() {
        let composed = try_compose_rename_and_edit(
            "notes/a.md",
            "b3:0000",
            "notes/renamed.md",
            "b3:0000",
            10,
            "notes/a.md",
            "b3:1111",
            42,
        )
        .expect("should compose");
        assert_eq!(composed.path, "notes/renamed.md");
        assert_eq!(composed.blob_id, "b3:1111");
        assert_eq!(composed.byte_length, 42);
    }
}
