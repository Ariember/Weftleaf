use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

/// Computes the deterministic cross-platform path comparison key (`path_fold_key`) for a
/// vault-relative path by normalizing separators to `/`, applying Unicode NFC, applying
/// locale-independent lowercase folding (including Greek final sigma normalization `ς` → `σ`),
/// and re-applying NFC per segment.
///
/// The original display path is always preserved separately; `path_fold_key` is only used to
/// detect cross-platform case and Unicode normalization collisions (e.g., Windows NTFS vs macOS
/// APFS/NFD vs Linux ext4).
pub fn compute_path_fold_key(relative_path: &str) -> String {
    if relative_path.is_empty() {
        return String::new();
    }

    relative_path
        .replace('\\', "/")
        .split('/')
        .map(fold_path_segment)
        .collect::<Vec<_>>()
        .join("/")
}

fn fold_path_segment(segment: &str) -> String {
    if segment.is_empty() {
        return String::new();
    }
    let nfc: String = segment.nfc().collect();
    let lowered: String = nfc
        .to_lowercase()
        .chars()
        .map(|ch| if ch == '\u{03C2}' { '\u{03C3}' } else { ch })
        .collect();
    lowered.nfc().collect()
}

/// Returns `true` when two vault-relative paths fold to the same cross-platform comparison key.
pub fn paths_fold_collide(a: &str, b: &str) -> bool {
    compute_path_fold_key(a) == compute_path_fold_key(b)
}

/// Describes two or more distinct vault-relative paths that collide under `path_fold_key`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathFoldCollision {
    pub fold_key: String,
    pub paths: Vec<String>,
}

/// Detects all cross-platform path folding collisions among a set of vault-relative paths.
///
/// Exact duplicate strings are deduplicated before collision detection; a collision is reported
/// whenever two or more distinct path spellings (e.g. `Notes/Doc.md` vs `notes/doc.md`, or NFC
/// `Café.md` vs NFD `Cafe\u{0301}.md`) map to the same `path_fold_key`.
pub fn detect_path_fold_collisions<S: AsRef<str>>(
    paths: impl IntoIterator<Item = S>,
) -> Vec<PathFoldCollision> {
    let mut grouped: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for raw in paths {
        let path = raw.as_ref().replace('\\', "/");
        let key = compute_path_fold_key(&path);
        let bucket = grouped.entry(key).or_default();
        if !bucket.iter().any(|existing| existing == &path) {
            bucket.push(path);
        }
    }

    grouped
        .into_iter()
        .filter_map(|(fold_key, mut group)| {
            if group.len() > 1 {
                group.sort();
                Some(PathFoldCollision {
                    fold_key,
                    paths: group,
                })
            } else {
                None
            }
        })
        .collect()
}

/// Returns the first path in `existing_paths` that shares the same `path_fold_key` as
/// `candidate_path` (including exact matches).
pub fn find_path_fold_conflict<'a>(
    candidate_path: &str,
    existing_paths: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let candidate_key = compute_path_fold_key(candidate_path);
    existing_paths
        .into_iter()
        .find(|existing| compute_path_fold_key(existing) == candidate_key)
}

/// Returns the first path in `existing_paths` that has a different spelling from `candidate_path`
/// yet collides with it under `path_fold_key` (e.g., case or NFC/NFD collision).
pub fn find_distinct_path_fold_conflict<'a>(
    candidate_path: &str,
    existing_paths: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let normalized_candidate = candidate_path.replace('\\', "/");
    let candidate_key = compute_path_fold_key(&normalized_candidate);
    existing_paths.into_iter().find(|existing| {
        let normalized_existing = existing.replace('\\', "/");
        normalized_existing != normalized_candidate
            && compute_path_fold_key(&normalized_existing) == candidate_key
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_ascii_case_and_separators_deterministically() {
        assert_eq!(
            compute_path_fold_key(r"Notes\2026\Sync-Design.MD"),
            "notes/2026/sync-design.md"
        );
        assert!(paths_fold_collide("Notes/README.md", "notes/readme.md"));
        assert!(!paths_fold_collide("Notes/README.md", "Notes/READMES.md"));
    }

    #[test]
    fn folds_unicode_nfc_and_nfd_identically() {
        // Precomposed U+00E9 vs decomposed 'e' + U+0301
        let nfc = "Notes/Café.md";
        let nfd = "notes/Cafe\u{0301}.MD";
        assert_ne!(nfc, nfd);
        assert_eq!(compute_path_fold_key(nfc), compute_path_fold_key(nfd));
        assert!(paths_fold_collide(nfc, nfd));

        // Korean Hangul NFC vs NFD
        let hangul_nfc = "메모/한글.md";
        let hangul_nfd = "메모/\u{1112}\u{1161}\u{11AB}\u{1100}\u{1173}\u{11AF}.md";
        assert_ne!(hangul_nfc, hangul_nfd);
        assert!(paths_fold_collide(hangul_nfc, hangul_nfd));
    }

    #[test]
    fn folds_greek_sigma_and_cjk_paths_consistently() {
        assert_eq!(
            compute_path_fold_key("ΟΔΟΣ.md"),
            compute_path_fold_key("οδοσ.md")
        );
        assert_eq!(
            compute_path_fold_key("项目笔记/2026 计划/架构设计.md"),
            "项目笔记/2026 计划/架构设计.md"
        );
    }

    #[test]
    fn detects_collisions_and_ignores_exact_duplicates() {
        let collisions = detect_path_fold_collisions([
            "Notes/Doc.md",
            "notes/doc.md",
            "Notes/Doc.md",
            "assets/Café.png",
            "assets/Cafe\u{0301}.png",
            "unique/file.md",
        ]);

        assert_eq!(collisions.len(), 2);
        assert_eq!(collisions[0].fold_key, "assets/café.png");
        assert_eq!(collisions[0].paths.len(), 2);
        assert_eq!(collisions[1].fold_key, "notes/doc.md");
        assert_eq!(
            collisions[1].paths,
            vec!["Notes/Doc.md".to_string(), "notes/doc.md".to_string()]
        );
    }

    #[test]
    fn finds_exact_and_distinct_fold_conflicts() {
        let existing = ["Notes/Doc.md", "assets/Logo.PNG"];
        assert_eq!(
            find_path_fold_conflict("notes/doc.md", existing),
            Some("Notes/Doc.md")
        );
        assert_eq!(
            find_distinct_path_fold_conflict("Notes/Doc.md", existing),
            None
        );
        assert_eq!(
            find_distinct_path_fold_conflict("notes/doc.md", existing),
            Some("Notes/Doc.md")
        );
    }
}
