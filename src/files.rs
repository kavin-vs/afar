//! Remote file tree shown in the sidebar: a flat list of rows; expanding a directory inserts its children below it.
//! Pure data. The app sends `ListDir` and feeds replies to `apply`.

use crate::proto::Entry;

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub path: String,
    pub name: String,
    pub dir: bool,
    pub depth: u16,
    pub open: bool,
}

#[derive(Default)]
pub struct Tree {
    /// `rows[0]` is the root once loaded; empty while the first listing is in flight.
    pub rows: Vec<Row>,
    pub sel: usize,
    pub offset: usize,
}

pub fn join(dir: &str, name: &str) -> String {
    if dir.ends_with('/') { format!("{dir}{name}") } else { format!("{dir}/{name}") }
}

pub fn parent_and_name(path: &str) -> (String, &str) {
    let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or(path);
    (parent(path), name)
}

pub fn parent(path: &str) -> String {
    match path.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) | None => "/".into(),
        Some((p, _)) => p.into(),
    }
}

impl Tree {
    pub fn selected(&self) -> Option<&Row> {
        self.rows.get(self.sel)
    }

    /// A listing arrived. A directory already in the tree expands in place; any other path becomes the new root.
    pub fn apply(&mut self, path: &str, entries: Vec<Entry>) {
        let children = |depth: u16| {
            entries.iter().map(move |e| Row {
                path: join(path, &e.name),
                name: e.name.clone(),
                dir: e.dir,
                depth,
                open: false,
            })
        };
        if let Some(i) = self.rows.iter().position(|r| r.dir && r.path == path) {
            self.collapse(i);
            self.rows[i].open = true;
            let depth = self.rows[i].depth + 1;
            self.rows.splice(i + 1..i + 1, children(depth));
        } else {
            let root = Row { path: path.into(), name: path.into(), dir: true, depth: 0, open: true };
            self.rows = std::iter::once(root).chain(children(1)).collect();
            self.sel = 0;
            self.offset = 0;
        }
    }

    /// Removes the rows under directory `i` and marks it closed.
    pub fn collapse(&mut self, i: usize) {
        let depth = self.rows[i].depth;
        let end = self.rows[i + 1..].iter().position(|r| r.depth <= depth).map_or(self.rows.len(), |n| i + 1 + n);
        self.rows.drain(i + 1..end);
        self.rows[i].open = false;
        if self.sel > i && self.sel < end {
            self.sel = i;
        }
    }

    pub fn parent_index(&self, i: usize) -> Option<usize> {
        let depth = self.rows.get(i)?.depth;
        self.rows[..i].iter().rposition(|r| r.depth < depth)
    }

    /// Keeps `sel` in range and visible in `height` rows.
    pub fn clamp(&mut self, height: usize) {
        self.sel = self.sel.min(self.rows.len().saturating_sub(1));
        let h = height.max(1);
        self.offset = self.offset.min(self.sel).max((self.sel + 1).saturating_sub(h));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, dir: bool) -> Entry {
        Entry { name: name.into(), dir }
    }

    fn names(t: &Tree) -> Vec<(u16, &str, bool)> {
        t.rows.iter().map(|r| (r.depth, r.name.as_str(), r.open)).collect()
    }

    #[test]
    fn expand_collapse_and_reroot() {
        let mut t = Tree::default();
        t.apply("/home/u", vec![e("src", true), e("a.txt", false)]);
        assert_eq!(names(&t), [(0, "/home/u", true), (1, "src", false), (1, "a.txt", false)]);
        assert_eq!(t.rows[1].path, "/home/u/src");

        t.apply("/home/u/src", vec![e("lib", true), e("main.rs", false)]);
        assert_eq!(names(&t)[1..4], [(1, "src", true), (2, "lib", false), (2, "main.rs", false)]);
        t.apply("/home/u/src/lib", vec![e("x.rs", false)]);
        assert_eq!(t.rows.len(), 6);
        assert_eq!(t.rows[3].name, "x.rs");
        assert_eq!(t.parent_index(3), Some(2), "x.rs → lib");
        assert_eq!(t.parent_index(4), Some(1), "main.rs → src");
        assert_eq!(t.parent_index(0), None);

        // Re-listing an open dir replaces its children instead of duplicating them.
        t.apply("/home/u/src", vec![e("main.rs", false)]);
        assert_eq!(names(&t), [(0, "/home/u", true), (1, "src", true), (2, "main.rs", false), (1, "a.txt", false)]);

        t.sel = 2;
        t.collapse(1);
        assert_eq!(names(&t), [(0, "/home/u", true), (1, "src", false), (1, "a.txt", false)]);
        assert_eq!(t.sel, 1, "selection inside a collapsed dir moves to it");

        t.apply("/home", vec![e("u", true)]);
        assert_eq!(names(&t), [(0, "/home", true), (1, "u", false)]);
        assert_eq!(t.sel, 0);
    }

    #[test]
    fn paths_and_clamp() {
        assert_eq!(join("/", "etc"), "/etc");
        assert_eq!(join("/a", "b"), "/a/b");
        assert_eq!(parent("/a/b"), "/a");
        assert_eq!(parent("/a"), "/");
        assert_eq!(parent("/"), "/");
        assert_eq!(parent_and_name("/etc/hosts"), ("/etc".into(), "hosts"));
        let mut t = Tree::default();
        t.apply("/", (0..10).map(|i| e(&i.to_string(), false)).collect());
        t.sel = 99;
        t.clamp(4);
        assert_eq!((t.sel, t.offset), (10, 7));
    }
}
