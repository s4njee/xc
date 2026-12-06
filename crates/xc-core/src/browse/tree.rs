//! A directory tree over an archive's flat list of entries (backlog BRW-3).
//!
//! Archives store a flat list. It may leave directories out, spell one path
//! several ways (`a/b`, `./a/b`, `a//b`), store the same path more than once
//! (tar appends), or use names that would escape the destination. The tree
//! settles all of that once, so that a file pane never resolves paths
//! itself.

use super::store::{Store, Time, flag, kind};
use super::{EntryId, EntryKind};
use crate::questions::Timestamp;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;

/// A node of an archive's tree ([`TreeView`]): a directory or a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct NodeId(pub u32);

/// Why a name is unsafe to extract as it is. Such entries stay in the tree,
/// flagged, rather than hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UnsafeName {
    /// The entry's name starts with `/`.
    Absolute,
    /// A `..` component, which would climb out of the destination.
    ParentDirectory,
    /// A control character, such as a newline, in a name.
    ControlCharacter,
}

/// One node, as a file pane shows it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct NodeInfo {
    /// The node.
    pub id: NodeId,
    /// Its last path component, for display.
    pub name: String,
    /// Its path from the root, components joined with `/`; empty for the
    /// root, and starting with `/` for an absolute name.
    pub path: String,
    /// What it is: the effective entry's kind, or a directory when no entry
    /// names it.
    pub kind: EntryKind,
    /// The entry that is in effect at this path: the last one the archive
    /// stores. None for a directory no entry names.
    pub entry: Option<EntryId>,
    /// Every entry at this path, in archive order. More than one when the
    /// archive stores the path more than once; the last is in effect.
    pub versions: Vec<EntryId>,
    /// A directory that no entry names, made up because entries are below
    /// it.
    pub implicit: bool,
    /// Why its name is unsafe, when it is: its own component, or one of
    /// its parents'. Absolute names are below a directory named `/`, and
    /// `..` components are directories named `..`, so that they stay apart
    /// from the names they would overwrite.
    pub unsafe_name: Option<UnsafeName>,
    /// The number of nodes directly in it.
    pub children: u32,
    /// The number of entries in effect at or below it.
    pub entries: u64,
    /// Its uncompressed size, or for a directory the sum of everything
    /// below it.
    pub size: u64,
    /// Its packed size, or the sum below it, when every entry's is known.
    pub packed_size: Option<u64>,
    /// When the effective entry was modified.
    pub modified: Option<Timestamp>,
}

/// How to order a directory's listing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SortBy {
    /// By name, ignoring case, numbers in names compared as numbers.
    #[default]
    Name,
    /// By size.
    Size,
    /// By modification time; unknown times first.
    Modified,
    /// By kind, then name.
    Kind,
    /// In archive order: a directory by the first entry at or below it.
    Archive,
}

/// What [`TreeView::list`] returns and in what order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ListOptions {
    /// The order.
    pub sort: SortBy,
    /// Reverse the order.
    pub descending: bool,
    /// Directories before files, whatever the order.
    pub directories_first: bool,
    /// Only names that contain this, ignoring case.
    pub filter: Option<String>,
    /// Skip this many, for paging.
    pub offset: usize,
    /// At most this many.
    pub limit: Option<usize>,
}

impl Default for ListOptions {
    fn default() -> Self {
        Self {
            sort: SortBy::Name,
            descending: false,
            directories_first: true,
            filter: None,
            offset: 0,
            limit: None,
        }
    }
}

impl ListOptions {
    /// Sorted by name, directories first, everything.
    pub fn new() -> Self {
        Self::default()
    }

    /// Sort by `sort`.
    pub fn sort(mut self, sort: SortBy, descending: bool) -> Self {
        self.sort = sort;
        self.descending = descending;
        self
    }

    /// Only names containing `text`.
    pub fn filter(mut self, text: impl Into<String>) -> Self {
        self.filter = Some(text.into());
        self
    }

    /// One page: `limit` nodes after the first `offset`.
    pub fn page(mut self, offset: usize, limit: usize) -> Self {
        self.offset = offset;
        self.limit = Some(limit);
        self
    }
}

/// A page of one directory's listing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Page {
    /// How many nodes match, on every page.
    pub total: usize,
    /// This page's nodes.
    pub nodes: Vec<NodeInfo>,
}

const NONE: u32 = u32::MAX;
const IMPLICIT: u8 = 1;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    /// The effective entry, or NONE.
    entry: u32,
    name: u32,
    name_len: u32,
    /// Children are `children[first_child..first_child + child_count]`.
    first_child: u32,
    child_count: u32,
    flags: u8,
    unsafe_name: Option<UnsafeName>,
    /// The first entry at or below it, for archive order.
    first: u32,
    entries: u64,
    size: u64,
    /// The packed sum, or u64::MAX when one is unknown.
    packed: u64,
}

/// The directory tree of an archive. Get one from
/// [`super::ArchiveIndex::tree`].
#[derive(Debug, Default)]
pub(crate) struct Tree {
    nodes: Vec<Node>,
    children: Vec<u32>,
    names: String,
    /// Entries at a path stored more than once, oldest first, by node.
    versions: HashMap<u32, Vec<u32>>,
    /// Which node each entry is in.
    node_of: Vec<u32>,
}

/// The component an absolute name starts with, so that `/etc` and `etc`
/// stay apart and everything below `/` is flagged.
const ROOT_COMPONENT: &str = "/";

/// A path's components, with empty and `.` components removed. An
/// absolute path starts with [`ROOT_COMPONENT`].
fn components(name: &str) -> Vec<&str> {
    let absolute = name.starts_with('/');
    absolute
        .then_some(ROOT_COMPONENT)
        .into_iter()
        .chain(
            name.split('/')
                .filter(|part| !part.is_empty() && *part != "."),
        )
        .collect()
}

/// Why `part`, a single component, is unsafe, if it is.
fn unsafe_component(part: &str) -> Option<UnsafeName> {
    if part == ROOT_COMPONENT {
        Some(UnsafeName::Absolute)
    } else if part == ".." {
        Some(UnsafeName::ParentDirectory)
    } else if part.chars().any(char::is_control) {
        Some(UnsafeName::ControlCharacter)
    } else {
        None
    }
}

fn empty_node(parent: u32, name: u32, name_len: u32, unsafe_name: Option<UnsafeName>) -> Node {
    Node {
        parent,
        entry: NONE,
        name,
        name_len,
        first_child: 0,
        child_count: 0,
        flags: IMPLICIT,
        unsafe_name,
        first: NONE,
        entries: 0,
        size: 0,
        packed: 0,
    }
}

impl Tree {
    /// Build the tree of `store`, whose entries are named `names`, in
    /// entry order.
    pub fn build(store: &Store, names: &[String]) -> Self {
        let mut tree = Tree {
            nodes: vec![empty_node(NONE, 0, 0, None)],
            node_of: Vec::with_capacity(names.len()),
            ..Tree::default()
        };
        // Children while building, by parent and name.
        let mut lookup: HashMap<(u32, &str), u32> = HashMap::with_capacity(names.len());
        let mut kids: Vec<Vec<u32>> = vec![Vec::new()];
        for (at, name) in names.iter().enumerate() {
            let mut node = 0u32;
            for part in components(name) {
                node = match lookup.get(&(node, part)) {
                    Some(&child) => child,
                    None => {
                        let child = tree.nodes.len() as u32;
                        let start = tree.names.len() as u32;
                        tree.names.push_str(part);
                        let flagged = tree.nodes[node as usize]
                            .unsafe_name
                            .or_else(|| unsafe_component(part));
                        tree.nodes
                            .push(empty_node(node, start, part.len() as u32, flagged));
                        kids[node as usize].push(child);
                        kids.push(Vec::new());
                        lookup.insert((node, part), child);
                        child
                    }
                };
            }
            let slot = &mut tree.nodes[node as usize];
            if slot.entry != NONE {
                tree.versions
                    .entry(node)
                    .or_insert_with(|| vec![slot.entry])
                    .push(at as u32);
            }
            slot.entry = at as u32;
            slot.flags &= !IMPLICIT;
            tree.node_of.push(node);
        }
        drop(lookup);
        // Flatten the children into one array, each directory's sorted by
        // name so that a lookup is a binary search.
        tree.children.reserve(tree.nodes.len().saturating_sub(1));
        for (at, mut list) in kids.into_iter().enumerate() {
            list.sort_unstable_by(|&a, &b| {
                tree.name(&tree.nodes[a as usize])
                    .cmp(tree.name(&tree.nodes[b as usize]))
            });
            tree.nodes[at].first_child = tree.children.len() as u32;
            tree.nodes[at].child_count = list.len() as u32;
            tree.children.extend(list);
        }
        // Sizes and counts, children before parents: every child was
        // created after its parent.
        for at in (0..tree.nodes.len()).rev() {
            let node = tree.nodes[at];
            let (mut entries, mut size, mut packed) = (node.entries, node.size, node.packed);
            if node.entry != NONE {
                let record = &store.records[node.entry as usize];
                entries += 1;
                if record.kind == kind::FILE {
                    size = size.saturating_add(record.size);
                    packed = match (record.has(flag::PACKED), packed) {
                        (true, sum) if sum != u64::MAX => sum.saturating_add(record.packed),
                        _ => u64::MAX,
                    };
                }
            }
            tree.nodes[at].entries = entries;
            tree.nodes[at].size = size;
            tree.nodes[at].packed = packed;
            let first = node.first.min(node.entry);
            tree.nodes[at].first = first;
            if node.parent != NONE {
                let parent = &mut tree.nodes[node.parent as usize];
                parent.first = parent.first.min(first);
                parent.entries += entries;
                parent.size = parent.size.saturating_add(size);
                parent.packed = if parent.packed == u64::MAX || packed == u64::MAX {
                    u64::MAX
                } else {
                    parent.packed.saturating_add(packed)
                };
            }
        }
        tree.nodes.shrink_to_fit();
        tree.names.shrink_to_fit();
        tree
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// The heap memory the tree holds, in bytes, roughly.
    pub fn memory(&self) -> usize {
        self.nodes.capacity() * std::mem::size_of::<Node>()
            + self.children.capacity() * 4
            + self.node_of.capacity() * 4
            + self.names.capacity()
            + self
                .versions
                .values()
                .map(|all| all.capacity() * 4 + 48)
                .sum::<usize>()
    }

    fn name(&self, node: &Node) -> &str {
        &self.names[node.name as usize..(node.name + node.name_len) as usize]
    }

    fn kids(&self, node: &Node) -> &[u32] {
        let start = node.first_child as usize;
        &self.children[start..start + node.child_count as usize]
    }

    /// The child of `node` named `part`.
    fn child(&self, node: u32, part: &str) -> Option<u32> {
        let kids = self.kids(&self.nodes[node as usize]);
        kids.binary_search_by(|&child| self.name(&self.nodes[child as usize]).cmp(part))
            .ok()
            .map(|at| kids[at])
    }
}

/// An archive's directory tree, with the index it describes.
#[derive(Clone, Copy)]
pub struct TreeView<'a> {
    pub(crate) tree: &'a Tree,
    pub(crate) store: &'a Store,
}

impl std::fmt::Debug for TreeView<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TreeView")
            .field("nodes", &self.tree.len())
            .finish()
    }
}

/// Compare names as people do: ignoring case, with runs of digits compared
/// by value, so `file2` comes before `file10`.
fn natural(a: &str, b: &str) -> Ordering {
    let mut a = a.chars().peekable();
    let mut b = b.chars().peekable();
    loop {
        match (a.peek().copied(), b.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let mut left = String::new();
                while let Some(digit) = a.next_if(char::is_ascii_digit) {
                    left.push(digit);
                }
                let mut right = String::new();
                while let Some(digit) = b.next_if(char::is_ascii_digit) {
                    right.push(digit);
                }
                let (l, r) = (left.trim_start_matches('0'), right.trim_start_matches('0'));
                let order = l.len().cmp(&r.len()).then_with(|| l.cmp(r));
                if order != Ordering::Equal {
                    return order;
                }
            }
            (Some(x), Some(y)) => {
                let order = x.to_lowercase().cmp(y.to_lowercase());
                if order != Ordering::Equal {
                    return order;
                }
                a.next();
                b.next();
            }
        }
    }
}

impl TreeView<'_> {
    /// The root directory.
    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    /// The number of nodes, the root included.
    pub fn len(&self) -> usize {
        self.tree.len()
    }

    /// Whether the tree has only its root.
    pub fn is_empty(&self) -> bool {
        self.tree.len() <= 1
    }

    /// The node `id`, or None when there is no such node.
    pub fn node(&self, id: NodeId) -> Option<NodeInfo> {
        let node = self.tree.nodes.get(id.0 as usize)?;
        Some(self.info(id, node))
    }

    /// The node `id`'s parent; None for the root.
    pub fn parent(&self, id: NodeId) -> Option<NodeId> {
        let node = self.tree.nodes.get(id.0 as usize)?;
        (node.parent != NONE).then_some(NodeId(node.parent))
    }

    /// The node that entry `id` is at.
    pub fn node_of(&self, entry: EntryId) -> Option<NodeId> {
        self.tree
            .node_of
            .get(entry.0 as usize)
            .map(|&node| NodeId(node))
    }

    /// The node at `path`, given as [`NodeInfo::path`] gives it or as an
    /// archive names it: `./`, repeated slashes and a trailing slash are
    /// ignored. Costs a binary search per component.
    pub fn lookup(&self, path: &str) -> Option<NodeId> {
        components(path)
            .into_iter()
            .try_fold(0, |node, part| self.tree.child(node, part))
            .map(NodeId)
    }

    /// The path of node `id`, for display.
    pub fn path(&self, id: NodeId) -> String {
        let mut parts = Vec::new();
        let mut at = id.0;
        while at != 0 && at != NONE {
            let node = &self.tree.nodes[at as usize];
            parts.push(self.tree.name(node));
            at = node.parent;
        }
        parts.reverse();
        match parts.split_first() {
            Some((&ROOT_COMPONENT, rest)) => format!("/{}", rest.join("/")),
            _ => parts.join("/"),
        }
    }

    fn info(&self, id: NodeId, node: &Node) -> NodeInfo {
        let record = (node.entry != NONE).then(|| &self.store.records[node.entry as usize]);
        let kind = match record.map(|record| record.kind) {
            None | Some(kind::DIRECTORY) => EntryKind::Directory,
            Some(kind::FILE) => EntryKind::File,
            Some(kind::SYMLINK) => EntryKind::Symlink,
            Some(kind::HARDLINK) => EntryKind::Hardlink,
            Some(_) => EntryKind::Other,
        };
        let versions = match self.tree.versions.get(&id.0) {
            Some(all) => all.iter().map(|&entry| EntryId(entry)).collect(),
            None if node.entry != NONE => vec![EntryId(node.entry)],
            None => Vec::new(),
        };
        NodeInfo {
            id,
            name: self.tree.name(node).to_owned(),
            path: self.path(id),
            kind,
            entry: (node.entry != NONE).then_some(EntryId(node.entry)),
            versions,
            implicit: node.flags & IMPLICIT != 0,
            unsafe_name: node.unsafe_name,
            children: node.child_count,
            entries: node.entries,
            size: node.size,
            packed_size: (node.packed != u64::MAX).then_some(node.packed),
            modified: record.and_then(|record| record.time(Time::Modified)).map(
                |(seconds, nanoseconds)| Timestamp {
                    seconds,
                    nanoseconds,
                },
            ),
        }
    }

    /// The nodes directly in `directory`, sorted, filtered and paged as
    /// `options` says. Costs time in the size of that directory only.
    pub fn list(&self, directory: NodeId, options: &ListOptions) -> Page {
        let Some(node) = self.tree.nodes.get(directory.0 as usize) else {
            return Page {
                total: 0,
                nodes: Vec::new(),
            };
        };
        let needle = options.filter.as_deref().map(str::to_lowercase);
        let mut kids: Vec<u32> = self
            .tree
            .kids(node)
            .iter()
            .copied()
            .filter(|&child| {
                needle.as_deref().is_none_or(|needle| {
                    self.tree
                        .name(&self.tree.nodes[child as usize])
                        .to_lowercase()
                        .contains(needle)
                })
            })
            .collect();
        let is_directory = |child: u32| {
            let node = &self.tree.nodes[child as usize];
            node.entry == NONE
                || self.store.records[node.entry as usize].kind == kind::DIRECTORY
                || node.child_count > 0
        };
        let modified = |child: u32| {
            let node = &self.tree.nodes[child as usize];
            (node.entry != NONE)
                .then(|| self.store.records[node.entry as usize].time(Time::Modified))
                .flatten()
        };
        let kind_rank = |child: u32| {
            let node = &self.tree.nodes[child as usize];
            if node.entry == NONE {
                kind::DIRECTORY
            } else {
                self.store.records[node.entry as usize].kind
            }
        };
        let by_name = |a: u32, b: u32| {
            natural(
                self.tree.name(&self.tree.nodes[a as usize]),
                self.tree.name(&self.tree.nodes[b as usize]),
            )
        };
        kids.sort_by(|&a, &b| {
            let order = match options.sort {
                SortBy::Name => by_name(a, b),
                SortBy::Size => self.tree.nodes[a as usize]
                    .size
                    .cmp(&self.tree.nodes[b as usize].size)
                    .then_with(|| by_name(a, b)),
                SortBy::Modified => modified(a).cmp(&modified(b)).then_with(|| by_name(a, b)),
                SortBy::Kind => kind_rank(a).cmp(&kind_rank(b)).then_with(|| by_name(a, b)),
                SortBy::Archive => self.tree.nodes[a as usize]
                    .first
                    .cmp(&self.tree.nodes[b as usize].first),
            };
            let order = if options.descending {
                order.reverse()
            } else {
                order
            };
            if options.directories_first {
                is_directory(b).cmp(&is_directory(a)).then(order)
            } else {
                order
            }
        });
        let total = kids.len();
        let nodes = kids
            .into_iter()
            .skip(options.offset)
            .take(options.limit.unwrap_or(usize::MAX))
            .map(|child| self.info(NodeId(child), &self.tree.nodes[child as usize]))
            .collect();
        Page { total, nodes }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::store::Builder;
    use std::time::Instant;

    fn tree_of(names: &[&str]) -> (Store, Tree) {
        let mut builder = Builder::default();
        for name in names {
            let record = builder.record(name.as_bytes(), kind::FILE).unwrap();
            builder.push(record).unwrap();
        }
        let store = builder.finish();
        let names: Vec<String> = names.iter().map(|name| name.to_string()).collect();
        let tree = Tree::build(&store, &names);
        (store, tree)
    }

    #[test]
    fn names_sort_naturally() {
        let mut names = vec!["file10", "File2", "file1", "a", "file02b"];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["a", "file1", "File2", "file02b", "file10"]);
    }

    #[test]
    fn listing_one_directory_of_a_million_entries_does_not_walk_the_index() {
        let mut names: Vec<String> = (0..1_000_000)
            .map(|n| format!("dir{:04}/file{n:07}", n / 1000))
            .collect();
        names.extend(["small/a".into(), "small/b".into(), "small/c".into()]);
        let mut builder = Builder::default();
        for name in &names {
            let record = builder.record(name.as_bytes(), kind::FILE).unwrap();
            builder.push(record).unwrap();
        }
        let store = builder.finish();
        let started = Instant::now();
        let tree = Tree::build(&store, &names);
        let build = started.elapsed();
        let view = TreeView {
            tree: &tree,
            store: &store,
        };
        let started = Instant::now();
        let small = view.lookup("small").unwrap();
        let page = view.list(small, &ListOptions::new());
        let listed = started.elapsed();
        assert_eq!(page.total, 3);
        assert_eq!(view.node(view.root()).unwrap().entries, 1_000_003);
        // A walk of the index would cost about as much as building the
        // tree; listing three children costs next to nothing.
        assert!(
            listed * 1000 < build,
            "listing took {listed:?}, building {build:?}"
        );
    }

    #[test]
    fn a_name_and_its_spellings_share_a_node() {
        let (store, tree) = tree_of(&["a/b", "./a/b", "a//b/", "/a/b", "a/./b"]);
        let view = TreeView {
            tree: &tree,
            store: &store,
        };
        let node = view.lookup("a/b").unwrap();
        assert_eq!(view.node_of(EntryId(1)), Some(node));
        let info = view.node(node).unwrap();
        assert_eq!(
            info.versions,
            [EntryId(0), EntryId(1), EntryId(2), EntryId(4)]
        );
        assert_eq!(info.entry, Some(EntryId(4)));
        let absolute = view.lookup("/a/b").unwrap();
        assert_ne!(absolute, node);
        assert_eq!(view.path(absolute), "/a/b");
        assert_eq!(
            view.node(absolute).unwrap().unsafe_name,
            Some(UnsafeName::Absolute)
        );
    }
}
