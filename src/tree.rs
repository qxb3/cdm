//! Scan the configured roots and merge them into one forest.
//!
//! The semantics are a union: a directory is shown iff some root covers it
//! (the root itself, or a descendant within that root's depth). Overlapping
//! roots therefore never duplicate an entry — `~/Dev` at depth 3 plus
//! `~/Dev/projects/cdm` at depth 2 is just one tree, with the deeper root
//! extending the subtree beyond the shallower root's reach.

use crate::config::{display_path, ExpandBehavior, Root, SearchLoc, Stats};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

/// Directory names never descended into (hidden ones included). An explicit
/// root is always shown itself; this only prunes what is found *below* it.
fn is_pruned(name: &str) -> bool {
    name.starts_with('.') || matches!(name, "node_modules" | "target" | "__pycache__")
}

#[derive(Debug, Default)]
pub struct Scan {
    /// Every directory covered by at least one root.
    pub included: BTreeSet<PathBuf>,
    /// Roots that are presently missing (shown, but not selectable).
    pub missing: BTreeSet<PathBuf>,
    /// Explicit roots and their configured depth, by path.
    pub explicit: BTreeMap<PathBuf, u32>,
}

/// Walk each root down to its depth. Symlinked subdirectories are not
/// followed (an explicitly added symlink is canonicalized beforehand, so it
/// still works as a root), which also makes cycles impossible.
pub fn scan(roots: &[Root]) -> Scan {
    let mut scan = Scan::default();
    for root in roots {
        scan.explicit.insert(root.path.clone(), root.depth);
        if !root.path.is_dir() {
            scan.included.insert(root.path.clone());
            scan.missing.insert(root.path.clone());
            continue;
        }
        let mut stack: Vec<(PathBuf, u32)> = vec![(root.path.clone(), root.depth)];
        while let Some((path, remaining)) = stack.pop() {
            scan.included.insert(path.clone());
            if remaining == 0 {
                continue;
            }
            let entries = match std::fs::read_dir(&path) {
                Ok(entries) => entries,
                Err(_) => continue, // unreadable: show the directory, not its contents
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str() else { continue };
                if is_pruned(name) {
                    continue;
                }
                let is_dir = entry.file_type().map(|t| t.is_dir()).unwrap_or(false);
                if is_dir {
                    stack.push((entry.path(), remaining - 1));
                }
            }
        }
    }
    scan
}

#[derive(Debug, Clone)]
pub struct Node {
    pub path: PathBuf,
    /// Text shown for this node: the full `~/...` path for a top-level node,
    /// the basename for everything below it.
    pub label: String,
    pub children: BTreeMap<PathBuf, Node>,
    pub explicit_depth: Option<u32>,
    pub missing: bool,
}

impl Node {
    fn new(path: &Path, label: String) -> Self {
        Self {
            path: path.to_path_buf(),
            label,
            children: BTreeMap::new(),
            explicit_depth: None,
            missing: false,
        }
    }

    pub fn has_children(&self) -> bool {
        !self.children.is_empty()
    }
}

fn basename(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| display_path(path))
}

/// Build the merged forest from a [`Scan`]. Top-level nodes are the highest
/// included ancestors, so shared prefixes merge into a single tree.
pub fn build_forest(scan: &Scan) -> Vec<Node> {
    let mut forest: BTreeMap<PathBuf, Node> = BTreeMap::new();
    for path in &scan.included {
        // Chain from the topmost included ancestor down to `path`. Every step
        // is included: a directory is only ever reached through its parents.
        let mut chain: Vec<PathBuf> = path
            .ancestors()
            .filter(|a| scan.included.contains(*a))
            .map(|a| a.to_path_buf())
            .collect();
        chain.reverse();
        let mut map = &mut forest;
        for (i, segment) in chain.iter().enumerate() {
            let is_top = i == 0;
            let node = map.entry(segment.clone()).or_insert_with(|| {
                let label = if is_top {
                    display_path(segment)
                } else {
                    basename(segment)
                };
                Node::new(segment, label)
            });
            if i + 1 == chain.len() {
                node.explicit_depth = scan.explicit.get(segment).copied();
                node.missing = scan.missing.contains(segment);
            }
            map = &mut node.children;
        }
    }
    forest.into_values().collect()
}

/// One displayable line of the flattened (visible) tree.
#[derive(Debug, Clone)]
pub struct Row {
    pub path: PathBuf,
    pub label: String,
    /// Tree-drawing prefix, e.g. `"│   ├── "`.
    pub prefix: String,
    /// 0 for a top-level node.
    pub depth: usize,
    pub has_visible_children: bool,
    pub collapsed: bool,
    pub explicit_depth: Option<u32>,
    pub missing: bool,
    /// Display-path of the full path, for status lines / `find`.
    pub display: String,
    /// Char indices into `label` matched by the query (for highlighting).
    /// Non-empty iff this row is a direct match (rather than an ancestor
    /// kept visible to hold the tree together).
    pub matched: Vec<usize>,
    /// Match quality for direct matches (0 for ancestors / no query).
    /// Higher is better; used to land the selection on the best hit.
    pub score: i64,
}

/// The text a query is matched against: the path *relative to the tree top*
/// (`Dev/projects/cdm`), with the top's `~/` dropped. Matching the full
/// absolute path would let a query hit an ancestor segment shared by every
/// entry (think `/tmp/cdm-…/anything` matching "cdm").
fn search_base(label: &str) -> String {
    label.strip_prefix("~/").unwrap_or(label).to_string()
}

fn child_search(parent_search: &str, child_label: &str) -> String {
    if parent_search == "/" {
        format!("/{child_label}")
    } else {
        format!("{parent_search}/{child_label}")
    }
}

/// Does `pattern` match `text` with its last character landing in the node's
/// own name (starting at `label_start` in `text`)? A match that ends in an
/// ancestor segment belongs to that ancestor, not to this node — so typing
/// "projects" surfaces `projects`, not everything under it. Matching
/// backwards finds the latest possible alignment, which is the one that
/// ends in the node's own name if any alignment does.
fn direct_match(pattern: &str, text: &str, label_start: usize) -> Option<Vec<usize>> {
    if pattern.is_empty() {
        return Some(Vec::new());
    }
    let text_chars: Vec<char> = text.chars().collect();
    let mut indices = vec![0usize; pattern.chars().count()];
    let mut limit = text_chars.len();
    for (slot, want) in indices.iter_mut().zip(pattern.chars().rev()) {
        let mut found = None;
        for i in (0..limit).rev() {
            let ch = text_chars[i];
            if ch == want || ch.eq_ignore_ascii_case(&want) {
                found = Some(i);
                break;
            }
        }
        let i = found?;
        *slot = i;
        limit = i;
    }
    indices.reverse();
    if *indices.last()? >= label_start {
        Some(indices)
    } else {
        None
    }
}

/// How a query is matched. A slashless query is matched against each node's
/// own name first — that's what you type a project name into, and it keeps
/// `tarp` from "matching" `…/suno-downloader/tampermonkey` by scattering
/// letters across ancestor segments. Only when *nothing* matches by name do
/// we fall back to matching the whole relative path, and a query containing
/// `/` (`projects/cdm`) always means the path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MatchMode {
    Basename,
    Path,
}

fn match_mode(forest: &[Node], query: &str) -> MatchMode {
    if query.is_empty() || query.contains('/') {
        return MatchMode::Path;
    }
    fn any_basename_q(node: &Node, is_top: bool, query: &str) -> bool {
        let own = own_name(node, is_top);
        if forward_alignment(query, &own).is_some() {
            return true;
        }
        node.children
            .values()
            .any(|c| any_basename_q(c, false, query))
    }
    if forest.iter().any(|n| any_basename_q(n, true, query)) {
        MatchMode::Basename
    } else {
        MatchMode::Path
    }
}

/// The node's own name: its basename, or for a top-level node the last
/// segment of its (tilde-stripped) label — `Dev` for `~/Dev`, `.config`
/// for `~/.config`, `games` for `/games`.
fn own_name(node: &Node, is_top: bool) -> String {
    if !is_top {
        return node.label.clone();
    }
    let base = search_base(&node.label);
    match base.rsplit('/').next() {
        Some(segment) if !segment.is_empty() => segment.to_string(),
        _ => base,
    }
}

/// Greedy case-insensitive subsequence alignment (earliest finish).
fn forward_alignment(pattern: &str, text: &str) -> Option<Vec<usize>> {
    if pattern.is_empty() {
        return Some(Vec::new());
    }
    let text_chars: Vec<char> = text.chars().collect();
    let mut indices = Vec::with_capacity(pattern.chars().count());
    let mut search_from = 0usize;
    for want in pattern.chars() {
        let mut found = None;
        for (i, &ch) in text_chars.iter().enumerate().skip(search_from) {
            if ch == want || ch.eq_ignore_ascii_case(&want) {
                found = Some(i);
                break;
            }
        }
        indices.push(found?);
        search_from = indices.last().unwrap() + 1;
    }
    Some(indices)
}

/// The direct match for a node under `mode`: (char indices into the node's
/// label, score). `None` if the node itself doesn't match.
fn direct_in_mode(
    mode: MatchMode,
    query: &str,
    node: &Node,
    is_top: bool,
    search_text: &str,
    label_start: usize,
) -> Option<(Vec<usize>, i64)> {
    match mode {
        MatchMode::Basename => {
            let own = own_name(node, is_top);
            let indices = forward_alignment(query, &own)?;
            let own_chars: Vec<char> = own.chars().collect();
            let score = score_indices(&own_chars, &indices);
            let offset = node.label.chars().count() - own.chars().count();
            Some((indices.into_iter().map(|i| i + offset).collect(), score))
        }
        MatchMode::Path => {
            // Match against the relative path, ending in the node's name…
            if let Some(indices) = direct_match(query, search_text, label_start) {
                let text_chars: Vec<char> = search_text.chars().collect();
                let score = score_indices(&text_chars, &indices);
                let delta = node.label.chars().count() as i64 - search_text.chars().count() as i64;
                let label_indices = indices
                    .into_iter()
                    .filter_map(|i| {
                        let li = i as i64 + delta;
                        usize::try_from(li)
                            .ok()
                            .filter(|&li| li < node.label.chars().count())
                    })
                    .collect();
                return Some((label_indices, score));
            }
            // …or against the full display path (catches `~/Dev/…` queries).
            let display = display_path(&node.path);
            let display_label_start = display.chars().count() - node.label.chars().count();
            let indices = direct_match(query, &display, display_label_start)?;
            let text_chars: Vec<char> = display.chars().collect();
            let score = score_indices(&text_chars, &indices);
            Some((
                indices
                    .into_iter()
                    .map(|i| i - display_label_start)
                    .collect(),
                score,
            ))
        }
    }
}

/// Does this node (or any descendant) directly match? Empty query matches all.
fn subtree_visible(
    mode: MatchMode,
    node: &Node,
    is_top: bool,
    query: &str,
    search_text: &str,
    label_start: usize,
) -> bool {
    if query.is_empty() {
        return true;
    }
    if direct_in_mode(mode, query, node, is_top, search_text, label_start).is_some() {
        return true;
    }
    node.children.values().any(|c| {
        let child_text = child_search(search_text, &c.label);
        let child_start = child_text.chars().count() - c.label.chars().count();
        subtree_visible(mode, c, false, query, &child_text, child_start)
    })
}

/// Bonus added to a fuzzy match score for a frequently picked directory.
/// Logarithmic, so the first few picks matter most and no amount of history
/// can overwhelm a clearly better textual match: 1 pick ≈ +6, 10 ≈ +24,
/// 100 ≈ +46 (a single matched character is worth 16).
pub fn frequency_bonus(count: u64) -> i64 {
    ((count as f64).ln_1p() * 10.0) as i64
}

/// The strongest usage signal in a subtree: (count, last_used). Used to
/// rank top-level roots by how much they're actually used.
fn subtree_usage(node: &Node, stats: &Stats) -> (u64, u64) {
    let own = (stats.count(&node.path), stats.last_used(&node.path));
    node.children
        .values()
        .map(|c| subtree_usage(c, stats))
        .max()
        .map_or(own, |best| own.max(best))
}

/// The collapsed set to actually flatten with, given the configured
/// expand behavior. While searching (non-empty query) every behavior
/// shows matches and their ancestors, so the manual folds pass through
/// (flatten ignores them until the query clears). With no query:
/// `expand_all_the_time` uses the manual folds as-is,
/// `expand_once_search` collapses everything below the top-level roots,
/// and `expand_current_only` expands only `selected` and its ancestors
/// (with no selection, everything branching is collapsed).
pub fn effective_collapsed(
    forest: &[Node],
    behavior: ExpandBehavior,
    query_empty: bool,
    manual: &HashSet<PathBuf>,
    selected: Option<&Path>,
) -> HashSet<PathBuf> {
    if !query_empty || behavior == ExpandBehavior::AllTheTime {
        return manual.clone();
    }
    fn collect(
        node: &Node,
        is_top: bool,
        behavior: ExpandBehavior,
        selected: Option<&Path>,
        out: &mut HashSet<PathBuf>,
    ) {
        if node.has_children() {
            let expanded = match behavior {
                ExpandBehavior::AllTheTime => true,
                ExpandBehavior::OnceSearch => is_top,
                ExpandBehavior::CurrentOnly => selected
                    .map(|sel| sel == node.path || sel.starts_with(&node.path))
                    .unwrap_or(false),
            };
            if !expanded {
                out.insert(node.path.clone());
            }
        }
        for child in node.children.values() {
            collect(child, false, behavior, selected, out);
        }
    }
    let mut collapsed = HashSet::new();
    for top in forest {
        collect(top, true, behavior, selected, &mut collapsed);
    }
    collapsed
}

/// Flatten the forest to the rows a tree view would show: pruned to matches
/// (plus their ancestors) while searching, and honoring collapsed nodes
/// otherwise. A non-empty query expands everything it needs.
///
/// With no query, siblings are ranked by frequency (most picked first,
/// then most recently picked, then alphabetical) and top-level roots by
/// the strongest usage anywhere in their subtree. While searching, each
/// direct match's score gains a [`frequency_bonus`] so history breaks
/// ties between textual matches. With `search_loc_top` the search results
/// additionally sort by subtree-best score, bubbling the best match to
/// the top of the tree right under the prompt; with the prompt at the
/// bottom the tree keeps its usual order and the best match sits closest
/// to the prompt instead.
pub fn flatten(
    forest: &[Node],
    query: &str,
    collapsed: &HashSet<PathBuf>,
    stats: &Stats,
    search_loc: SearchLoc,
) -> Vec<Row> {
    let mode = match_mode(forest, query);
    let rank_search = !query.is_empty() && search_loc == SearchLoc::Top;
    let mut rows = Vec::new();
    let mut tops: Vec<&Node> = forest
        .iter()
        .filter(|node| subtree_visible(mode, node, true, query, &search_base(&node.label), 0))
        .collect();
    if query.is_empty() {
        tops.sort_by(|a, b| {
            subtree_usage(b, stats)
                .cmp(&subtree_usage(a, stats))
                .then_with(|| a.path.cmp(&b.path))
        });
    } else if rank_search {
        tops.sort_by_cached_key(|node| {
            Reverse(subtree_best_score(
                mode,
                node,
                true,
                query,
                &search_base(&node.label),
                0,
                stats,
            ))
        });
    }
    let last_top = tops.len().saturating_sub(1);
    for (i, node) in tops.iter().enumerate() {
        let search_text = search_base(&node.label);
        walk(
            node,
            "",
            i == last_top,
            true,
            0,
            query,
            collapsed,
            &search_text,
            0,
            &mut rows,
            mode,
            stats,
            rank_search,
        );
    }
    rows
}

/// The best direct-match score anywhere in a subtree (including the node
/// itself), frequency bonus included. Used to bubble the winning branch
/// upward when search results are ranked.
fn subtree_best_score(
    mode: MatchMode,
    node: &Node,
    is_top: bool,
    query: &str,
    search_text: &str,
    label_start: usize,
    stats: &Stats,
) -> i64 {
    let own = direct_in_mode(mode, query, node, is_top, search_text, label_start)
        .map(|(_, score)| score + frequency_bonus(stats.count(&node.path)))
        .unwrap_or(i64::MIN);
    node.children.values().fold(own, |best, child| {
        let child_text = child_search(search_text, &child.label);
        let child_start = child_text.chars().count() - child.label.chars().count();
        best.max(subtree_best_score(
            mode,
            child,
            false,
            query,
            &child_text,
            child_start,
            stats,
        ))
    })
}

#[allow(clippy::too_many_arguments)]
fn walk(
    node: &Node,
    ancestor_prefix: &str,
    is_last: bool,
    is_top: bool,
    depth: usize,
    query: &str,
    collapsed: &HashSet<PathBuf>,
    search_text: &str,
    label_start: usize,
    rows: &mut Vec<Row>,
    mode: MatchMode,
    stats: &Stats,
    rank_search: bool,
) {
    let prefix = if is_top {
        String::new()
    } else if is_last {
        format!("{ancestor_prefix}└── ")
    } else {
        format!("{ancestor_prefix}├── ")
    };
    let is_collapsed = query.is_empty() && collapsed.contains(&node.path);
    let mut visible_children: Vec<&Node> = if is_collapsed {
        Vec::new()
    } else {
        node.children
            .values()
            .filter(|c| {
                let child_text = child_search(search_text, &c.label);
                let child_start = child_text.chars().count() - c.label.chars().count();
                subtree_visible(mode, c, false, query, &child_text, child_start)
            })
            .collect()
    };
    if query.is_empty() {
        // Rank siblings by usage: most picked first, then most recent.
        // The sort is stable, so unused siblings keep alphabetical order.
        visible_children.sort_by(|a, b| {
            let ka = (stats.count(&a.path), stats.last_used(&a.path));
            let kb = (stats.count(&b.path), stats.last_used(&b.path));
            kb.cmp(&ka)
        });
    } else if rank_search {
        // Prompt at the top: float the branch containing the best match
        // to the top of its siblings, recursively, so the best result
        // lands right under the prompt. Stable: ties stay alphabetical.
        visible_children.sort_by_cached_key(|child| {
            let child_text = child_search(search_text, &child.label);
            let child_start = child_text.chars().count() - child.label.chars().count();
            Reverse(subtree_best_score(
                mode,
                child,
                false,
                query,
                &child_text,
                child_start,
                stats,
            ))
        });
    }
    let display = display_path(&node.path);
    let (matched, score) = if query.is_empty() {
        (Vec::new(), 0)
    } else {
        direct_in_mode(mode, query, node, is_top, search_text, label_start)
            .map(|(indices, score)| (indices, score + frequency_bonus(stats.count(&node.path))))
            .unwrap_or_default()
    };
    rows.push(Row {
        path: node.path.clone(),
        label: node.label.clone(),
        prefix,
        depth,
        has_visible_children: !visible_children.is_empty(),
        collapsed: is_collapsed && node.has_children(),
        explicit_depth: node.explicit_depth,
        missing: node.missing,
        display,
        matched,
        score,
    });
    let child_prefix = if is_top {
        String::new()
    } else if is_last {
        format!("{ancestor_prefix}    ")
    } else {
        format!("{ancestor_prefix}│   ")
    };
    let last = visible_children.len().saturating_sub(1);
    for (i, child) in visible_children.iter().enumerate() {
        let child_text = child_search(search_text, &child.label);
        let child_start = child_text.chars().count() - child.label.chars().count();
        walk(
            child,
            &child_prefix,
            i == last,
            false,
            depth + 1,
            query,
            collapsed,
            &child_text,
            child_start,
            rows,
            mode,
            stats,
            rank_search,
        );
    }
}

/// All included paths in display order (used by `find` and the non-TTY fallback).
pub fn all_paths(forest: &[Node]) -> Vec<PathBuf> {
    fn collect(node: &Node, out: &mut Vec<PathBuf>) {
        out.push(node.path.clone());
        for child in node.children.values() {
            collect(child, out);
        }
    }
    let mut out = Vec::new();
    for node in forest {
        collect(node, &mut out);
    }
    out
}

fn score_indices(text_chars: &[char], indices: &[usize]) -> i64 {
    let mut score: i64 = 0;
    let mut prev_matched: Option<usize> = None;
    for &i in indices {
        score += 16;
        let prev_char = if i == 0 {
            None
        } else {
            Some(text_chars[i - 1])
        };
        let boundary = i == 0
            || matches!(prev_char, Some('/' | '-' | '_' | '.' | ' '))
            || (prev_char.map(|p| p.is_lowercase()).unwrap_or(false)
                && text_chars[i].is_uppercase());
        if boundary {
            score += 10;
        }
        if let Some(prev) = prev_matched {
            if i == prev + 1 {
                score += 12;
            } else {
                score -= (i - prev - 1) as i64;
            }
        }
        prev_matched = Some(i);
    }
    score
}

/// Best fuzzy match over every included path, using the same matching rules
/// as tree filtering ([`MatchMode`]) plus a [`frequency_bonus`] per pick.
/// Missing roots are skipped. Ties go to the shorter path.
pub fn best_match(forest: &[Node], query: &str, stats: &Stats) -> Option<PathBuf> {
    if query.is_empty() {
        return None;
    }
    let mode = match_mode(forest, query);
    #[allow(clippy::too_many_arguments)]
    fn consider(
        mode: MatchMode,
        node: &Node,
        is_top: bool,
        search_text: &str,
        label_start: usize,
        query: &str,
        stats: &Stats,
        best: &mut Option<(i64, usize, PathBuf)>,
    ) {
        if !node.missing {
            if let Some((_, score)) =
                direct_in_mode(mode, query, node, is_top, search_text, label_start)
            {
                let score = score + frequency_bonus(stats.count(&node.path));
                let len = node.path.components().count();
                let better = match best {
                    None => true,
                    Some((best_score, best_len, _)) => {
                        score > *best_score || (score == *best_score && len < *best_len)
                    }
                };
                if better {
                    *best = Some((score, len, node.path.clone()));
                }
            }
        }
        for child in node.children.values() {
            let child_text = child_search(search_text, &child.label);
            let child_start = child_text.chars().count() - child.label.chars().count();
            consider(
                mode,
                child,
                false,
                &child_text,
                child_start,
                query,
                stats,
                best,
            );
        }
    }
    let mut best = None;
    for node in forest {
        consider(
            mode,
            node,
            true,
            &search_base(&node.label),
            0,
            query,
            stats,
            &mut best,
        );
    }
    best.map(|(_, _, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_project(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tree-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn mkdirs(root: &Path, paths: &[&str]) {
        for p in paths {
            std::fs::create_dir_all(root.join(p)).unwrap();
        }
    }

    fn labels(rows: &[Row]) -> Vec<String> {
        rows.iter().map(|r| r.label.clone()).collect()
    }

    #[test]
    fn depth_limits_include_root_and_descendants() {
        let base = temp_project("depth");
        mkdirs(&base, &["a/b/c", "a/b2"]);
        std::fs::write(base.join("a/file"), "x").unwrap();

        let scan0 = scan(&[Root {
            path: base.clone(),
            depth: 0,
        }]);
        assert_eq!(scan0.included.len(), 1);

        let scan1 = scan(&[Root {
            path: base.join("a"),
            depth: 1,
        }]);
        assert!(scan1.included.contains(&base.join("a")));
        assert!(scan1.included.contains(&base.join("a/b")));
        assert!(scan1.included.contains(&base.join("a/b2")));
        assert!(!scan1.included.contains(&base.join("a/b/c")));
        assert!(!scan1.included.contains(&base.join("a/file")));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn overlapping_roots_merge_into_one_tree() {
        let base = temp_project("merge");
        mkdirs(
            &base,
            &["Dev/projects/cdm/src", "Dev/projects/other", "Dev/tests"],
        );
        let dev = base.join("Dev");
        // ~/Dev depth 1, plus a deeper explicit root inside it.
        let scan = scan(&[
            Root {
                path: dev.clone(),
                depth: 1,
            },
            Root {
                path: dev.join("projects/cdm"),
                depth: 1,
            },
        ]);
        let forest = build_forest(&scan);
        assert_eq!(forest.len(), 1, "one top-level node, not two");
        assert_eq!(forest[0].path, dev);
        let rows = flatten(
            &forest,
            "",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        // cdm/src appears even though it is below Dev's depth of 1.
        assert!(labels(&rows).iter().any(|l| l == "src"));
        assert!(rows.iter().any(|r| r.path == dev.join("projects/cdm/src")));
        // The explicit inner root is marked, the outer one too, others not.
        let cdm = rows.iter().find(|r| r.label == "cdm").unwrap();
        assert_eq!(cdm.explicit_depth, Some(1));
        assert_eq!(rows[0].explicit_depth, Some(1));
        assert_eq!(
            rows.iter()
                .find(|r| r.label == "projects")
                .unwrap()
                .explicit_depth,
            None
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn hidden_and_noise_dirs_are_pruned_below_root() {
        let base = temp_project("prune");
        mkdirs(
            &base,
            &[
                "proj/.git",
                "proj/.hidden",
                "proj/node_modules/x",
                "proj/target",
                "proj/visible",
            ],
        );
        let scan = scan(&[Root {
            path: base.join("proj"),
            depth: 2,
        }]);
        assert!(scan.included.contains(&base.join("proj/visible")));
        assert!(!scan.included.contains(&base.join("proj/.git")));
        assert!(!scan.included.contains(&base.join("proj/.hidden")));
        assert!(!scan.included.contains(&base.join("proj/node_modules")));
        assert!(!scan.included.contains(&base.join("proj/target")));
        // ...but an explicitly added hidden directory is its own root.
        let scan2 = crate::tree::scan(&[Root {
            path: base.join("proj/.git"),
            depth: 0,
        }]);
        assert!(scan2.included.contains(&base.join("proj/.git")));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn missing_root_is_shown_but_flagged() {
        let base = temp_project("missing");
        let gone = base.join("gone");
        let scan = scan(&[Root {
            path: gone.clone(),
            depth: 2,
        }]);
        let forest = build_forest(&scan);
        let rows = flatten(
            &forest,
            "",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        assert_eq!(rows.len(), 1);
        assert!(rows[0].missing);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn query_keeps_matches_and_ancestors_only() {
        let base = temp_project("query");
        mkdirs(
            &base,
            &["Dev/projects/cdm", "Dev/projects/other", "Dev/tests"],
        );
        // Root above the shared prefix so the tree has real ancestors.
        let scan = scan(&[Root {
            path: base.clone(),
            depth: 3,
        }]);
        let forest = build_forest(&scan);
        let rows = flatten(
            &forest,
            "cdm",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        let paths: Vec<&Path> = rows.iter().map(|r| r.path.as_path()).collect();
        assert!(paths.contains(&base.join("Dev/projects/cdm").as_path()));
        assert!(paths.contains(&base.join("Dev/projects").as_path()));
        assert!(!paths.contains(&base.join("Dev/projects/other").as_path()));
        assert!(!paths.contains(&base.join("Dev/tests").as_path()));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn collapsed_node_hides_children() {
        let base = temp_project("collapse");
        mkdirs(&base, &["Dev/projects/cdm"]);
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 3,
        }]);
        let forest = build_forest(&scan);
        let mut collapsed = HashSet::new();
        collapsed.insert(base.join("Dev/projects"));
        let rows = flatten(&forest, "", &collapsed, &Stats::default(), SearchLoc::Top);
        assert!(!labels(&rows).iter().any(|l| l == "cdm"));
        let projects = rows.iter().find(|r| r.label == "projects").unwrap();
        assert!(projects.collapsed);
        assert!(!projects.has_visible_children);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn basename_search_ignores_ancestor_scatter() {
        // Regression: "tarp" must find tarpi, not anything whose *ancestors*
        // happen to contain t…a…r…p in order.
        let base = temp_project("tarp");
        mkdirs(
            &base,
            &[
                "Dev/contribs/mirage-realms/pkg",
                "Dev/projects/annoying-proj/recipe",
                "Dev/projects/suno-downloader/tampermonkey",
                "Dev/projects/tarpi",
            ],
        );
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 3,
        }]);
        let forest = build_forest(&scan);
        let rows = flatten(
            &forest,
            "tarp",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        let paths: Vec<PathBuf> = rows.iter().map(|r| r.path.clone()).collect();
        assert_eq!(
            paths,
            vec![
                base.join("Dev"),
                base.join("Dev/projects"),
                base.join("Dev/projects/tarpi"),
            ],
            "only tarpi matches tarp, plus its ancestors:\n{rows:?}"
        );
        let tarpi = rows.last().unwrap();
        assert!(!tarpi.matched.is_empty());
        assert!(tarpi.score > 0);
        assert!(rows[..2].iter().all(|r| r.matched.is_empty()));
        assert_eq!(
            best_match(&forest, "tarp", &Stats::default()),
            Some(base.join("Dev/projects/tarpi"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn slash_query_matches_path_and_fallback_covers_cross_segment() {
        let base = temp_project("slashq");
        mkdirs(&base, &["Dev/projects/cdm", "Dev/projects/other"]);
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 2,
        }]);
        let forest = build_forest(&scan);
        // Explicit path query.
        let rows = flatten(
            &forest,
            "projects/cdm",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        assert!(rows.iter().any(|r| r.path == base.join("Dev/projects/cdm")));
        assert!(!rows
            .iter()
            .any(|r| r.path == base.join("Dev/projects/other")));
        // No basename matches "projcdm", so the path fallback kicks in.
        let rows = flatten(
            &forest,
            "projcdm",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        assert!(
            rows.iter().any(|r| r.path == base.join("Dev/projects/cdm")),
            "cross-segment fallback should find cdm: {rows:?}"
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn expand_behaviors_collapse_as_configured() {
        let base = temp_project("expand");
        mkdirs(
            &base,
            &[
                "Dev/projects/cdm/src",
                "Dev/projects/other/x",
                "Dev/tests/ai",
            ],
        );
        let dev = base.join("Dev");
        let scan = scan(&[Root {
            path: dev.clone(),
            depth: 4,
        }]);
        let forest = build_forest(&scan);
        let manual = HashSet::new();
        let paths_of =
            |rows: &[Row]| -> Vec<PathBuf> { rows.iter().map(|r| r.path.clone()).collect() };

        // expand_all_the_time: manual folds pass through untouched.
        let collapsed =
            effective_collapsed(&forest, ExpandBehavior::AllTheTime, true, &manual, None);
        assert!(collapsed.is_empty());
        let rows = flatten(&forest, "", &collapsed, &Stats::default(), SearchLoc::Top);
        assert!(paths_of(&rows).contains(&dev.join("projects/cdm/src")));

        // expand_once_search, empty input: roots expanded, rest collapsed.
        let collapsed =
            effective_collapsed(&forest, ExpandBehavior::OnceSearch, true, &manual, None);
        let rows = flatten(&forest, "", &collapsed, &Stats::default(), SearchLoc::Top);
        assert!(paths_of(&rows).contains(&dev.join("projects")));
        assert!(paths_of(&rows).contains(&dev.join("tests")));
        assert!(!paths_of(&rows).contains(&dev.join("projects/cdm")));
        // ...but once searching, matches expand again.
        let collapsed =
            effective_collapsed(&forest, ExpandBehavior::OnceSearch, false, &manual, None);
        let rows = flatten(
            &forest,
            "cdm",
            &collapsed,
            &Stats::default(),
            SearchLoc::Top,
        );
        assert!(paths_of(&rows).contains(&dev.join("projects/cdm")));
        assert!(paths_of(&rows).contains(&dev.join("projects")));

        // expand_current_only around projects/cdm: ancestors + cdm itself
        // expanded; siblings' subtrees (other/x, tests/ai) stay collapsed.
        let current = dev.join("projects/cdm");
        let collapsed = effective_collapsed(
            &forest,
            ExpandBehavior::CurrentOnly,
            true,
            &manual,
            Some(&current),
        );
        let rows = flatten(&forest, "", &collapsed, &Stats::default(), SearchLoc::Top);
        let paths = paths_of(&rows);
        assert!(paths.contains(&dev.join("projects/other")), "{paths:?}");
        assert!(paths.contains(&dev.join("projects/cdm/src")), "{paths:?}");
        assert!(!paths.contains(&dev.join("projects/other/x")), "{paths:?}");
        assert!(!paths.contains(&dev.join("tests/ai")), "{paths:?}");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn top_search_bubbles_best_match_to_the_top_bottom_keeps_order() {
        // Two branches with equally good textual matches for "pro"; the
        // zzz one wins only through frequency. With the prompt on top the
        // winning branch sorts first (best match right under the root);
        // with the prompt at the bottom the tree order is untouched.
        let base = temp_project("ranktop");
        mkdirs(&base, &["Dev/aaa/protarget", "Dev/zzz/protarget2"]);
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 2,
        }]);
        let forest = build_forest(&scan);
        let mut stats = Stats::new();
        for _ in 0..20 {
            stats.record_at(&base.join("Dev/zzz/protarget2"), 100);
        }
        fn names(rows: &[Row]) -> Vec<&str> {
            rows.iter().skip(1).map(|r| r.label.as_str()).collect()
        }
        let rows = flatten(&forest, "pro", &HashSet::new(), &stats, SearchLoc::Top);
        assert_eq!(names(&rows), vec!["zzz", "protarget2", "aaa", "protarget"]);
        let rows = flatten(&forest, "pro", &HashSet::new(), &stats, SearchLoc::Bottom);
        assert_eq!(names(&rows), vec!["aaa", "protarget", "zzz", "protarget2"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn frequency_ranks_siblings_when_browsing() {
        let base = temp_project("rankbrowse");
        mkdirs(&base, &["Dev/aaa", "Dev/bbb", "Dev/ccc"]);
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 1,
        }]);
        let forest = build_forest(&scan);

        // No history: alphabetical.
        let rows = flatten(
            &forest,
            "",
            &HashSet::new(),
            &Stats::default(),
            SearchLoc::Top,
        );
        let names: Vec<&str> = rows.iter().skip(1).map(|r| r.label.as_str()).collect();
        assert_eq!(names, vec!["aaa", "bbb", "ccc"]);

        // bbb picked often, ccc once: they float above aaa.
        let mut stats = Stats::new();
        for _ in 0..5 {
            stats.record_at(&base.join("Dev/bbb"), 100);
        }
        stats.record_at(&base.join("Dev/ccc"), 200);
        let rows = flatten(&forest, "", &HashSet::new(), &stats, SearchLoc::Top);
        let names: Vec<&str> = rows.iter().skip(1).map(|r| r.label.as_str()).collect();
        assert_eq!(names, vec!["bbb", "ccc", "aaa"]);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn frequency_breaks_search_ties() {
        let base = temp_project("ranksearch");
        mkdirs(&base, &["Dev/alpha", "Dev/alpine"]);
        let scan = scan(&[Root {
            path: base.join("Dev"),
            depth: 1,
        }]);
        let forest = build_forest(&scan);

        // Equal textual matches for "alp": alphabetical/first wins plain,
        // but a frequently picked alpine outscores alpha.
        assert_eq!(
            best_match(&forest, "alp", &Stats::default()),
            Some(base.join("Dev/alpha"))
        );
        let mut stats = Stats::new();
        for _ in 0..20 {
            stats.record_at(&base.join("Dev/alpine"), 100);
        }
        assert_eq!(
            best_match(&forest, "alp", &stats),
            Some(base.join("Dev/alpine"))
        );
        let rows = flatten(&forest, "alp", &HashSet::new(), &stats, SearchLoc::Top);
        let alpine = rows.iter().find(|r| r.label == "alpine").unwrap();
        let alpha = rows.iter().find(|r| r.label == "alpha").unwrap();
        assert!(
            alpine.score > alpha.score,
            "{} !> {}",
            alpine.score,
            alpha.score
        );
        // Bonus is logarithmic and bounded well below a character match.
        assert_eq!(frequency_bonus(0), 0);
        assert!(frequency_bonus(1) > 0);
        assert!(frequency_bonus(100) < 16 * 4);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn fuzzy_matching_and_scoring() {
        // A match must end in the node's own name: "cdm" finds .../cdm but
        // not .../other, whose ancestors merely contain the letters.
        let text = "Dev/projects/cdm";
        let label_start = text.chars().count() - "cdm".len();
        assert!(direct_match("cdm", text, label_start).is_some());
        assert!(direct_match("CDM", text, label_start).is_some());
        assert!(direct_match("xyz", text, label_start).is_none());
        let other = "Dev/projects/other";
        let other_start = other.chars().count() - "other".len();
        assert!(direct_match("cdm", other, other_start).is_none());
        // Scores reward boundary starts and consecutive runs.
        let boundary_text: Vec<char> = "~/cd".chars().collect();
        let boundary = direct_match("cd", "~/cd", 2).unwrap();
        let scattered_text: Vec<char> = "~/cxxxxxd".chars().collect();
        let scattered = direct_match("cd", "~/cxxxxxd", 2).unwrap();
        assert!(
            score_indices(&boundary_text, &boundary) > score_indices(&scattered_text, &scattered)
        );
    }

    #[test]
    fn best_match_prefers_boundary_hit() {
        let base = temp_project("best");
        mkdirs(&base, &["ccc", "cdm"]);
        let scan = scan(&[Root {
            path: base.clone(),
            depth: 1,
        }]);
        let forest = build_forest(&scan);
        assert_eq!(
            best_match(&forest, "cdm", &Stats::default()),
            Some(base.join("cdm"))
        );
        assert_eq!(best_match(&forest, "zzz", &Stats::default()), None);
        let _ = std::fs::remove_dir_all(&base);
    }
}
