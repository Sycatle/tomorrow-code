//! The folders a session's `Glob` calls went through, kept between calls: a glob reads a folder
//! again only when its modification time changed, so that a search over a hundred thousand files
//! costs a `stat` per folder rather than a full walk, and allocates nothing for the folders that
//! did not change. Nothing is read before the first glob. The files' own times are not kept:
//! writing a file does not move its folder's time, so `Glob` reads them for the files it shows.
//!
//! A folder's modification time moves whenever an entry is created, removed or renamed in it,
//! whoever does it: the tools, a command, the user's editor. A listing taken while its folder's
//! time could still move without showing (within [`RACY`] of it, as git's racy entries) is read
//! again next time.

use std::fs;
use std::ops::ControlFlow;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A listing taken less than this after its folder last changed is not trusted: timestamps are
/// coarse, and a change in the same tick would not move the folder's time.
const RACY: Duration = Duration::from_secs(2);

/// The cached folders, by the roots the globs searched.
#[derive(Default)]
pub(crate) struct FileTree {
    roots: Vec<Root>,
    /// The entries of the folder being read again, before they are sorted: kept for the next.
    listing: Listing,
}

type Listing = Vec<(String, Kind)>;

/// A folder a glob searched, and its listing.
struct Root {
    path: PathBuf,
    dir: Dir,
}

impl Root {
    /// The folder `root` under this one, with `path` set to it.
    fn descend<'a>(
        &'a mut self,
        path: &mut PathBuf,
        root: &Path,
        listing: &mut Listing,
    ) -> Option<&'a mut Dir> {
        path.clone_from(&self.path);
        let within = root.strip_prefix(&self.path).ok()?;
        self.dir.descend(path, within, listing)
    }
}

impl FileTree {
    /// Calls `visit` with the path of every file in the folder `below` of `root` (symlinks are
    /// not followed, as ripgrep does not), dotfiles and dot-folders included unless `hidden` is
    /// false. `root` is an existing folder, absolute, and is followed if it is a symlink; nothing
    /// is visited when `below` is not a folder in it. `visit` breaks to stop the walk, which then
    /// breaks too.
    pub(crate) fn files(
        &mut self,
        root: &Path,
        below: &Path,
        hidden: bool,
        visit: &mut impl FnMut(&Path) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        let mut index = self.root_of(root).unwrap_or_else(|| self.add(root));
        let mut path = PathBuf::new();
        let listing = &mut self.listing;
        // `None`: a folder between the cached root and `root` is a symlink, or is gone; `root` is
        // then cached on its own.
        if self.roots[index]
            .descend(&mut path, root, listing)
            .is_none()
        {
            index = self.add(root);
        }
        let listing = &mut self.listing;
        let Some(dir) = self.roots[index].descend(&mut path, root, listing) else {
            return ControlFlow::Continue(());
        };
        match dir.descend(&mut path, below, listing) {
            Some(dir) => dir.walk(&mut path, hidden, listing, visit),
            None => ControlFlow::Continue(()),
        }
    }

    fn add(&mut self, root: &Path) -> usize {
        self.roots.push(Root {
            path: root.to_path_buf(),
            dir: Dir::default(),
        });
        self.roots.len() - 1
    }

    /// The cached root that holds `root`, the deepest when several do.
    fn root_of(&self, root: &Path) -> Option<usize> {
        self.roots
            .iter()
            .enumerate()
            .filter(|(_, cached)| root.starts_with(&cached.path))
            .max_by_key(|(_, cached)| cached.path.as_os_str().len())
            .map(|(index, _)| index)
    }
}

/// One folder: its entries sorted by name, the folders among them listed in turn once a glob went
/// through them.
#[derive(Default)]
struct Dir {
    /// The folder's modification time when it was listed; `None` until it is listed, or when the
    /// listing is racy.
    stamp: Option<SystemTime>,
    /// The names of the entries, end to end.
    names: String,
    entries: Vec<Entry>,
    /// The sub-folders, in the order of their entries.
    subdirs: Vec<Dir>,
}

/// The name of entry `index` in the names `names` holds end to end.
fn name<'a>(names: &'a str, entries: &[Entry], index: usize) -> &'a str {
    let start = index
        .checked_sub(1)
        .map_or(0, |before| entries[before].end as usize);
    &names[start..entries[index].end as usize]
}

#[derive(Clone, Copy)]
struct Entry {
    /// The end of the name in `names`.
    end: u32,
    kind: Kind,
    /// The index of the folder in `subdirs`, for a folder.
    child: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    File,
    Dir,
    /// A symlink, a socket, a device: never listed nor followed.
    Other,
}

impl Dir {
    fn name(&self, index: usize) -> &str {
        name(&self.names, &self.entries, index)
    }

    /// The folder at `below` under this one, which `path` names, with `path` extended to it;
    /// `None` when a component of `below` is not a folder of the listing.
    fn descend<'a>(
        &'a mut self,
        path: &mut PathBuf,
        below: &Path,
        listing: &mut Listing,
    ) -> Option<&'a mut Dir> {
        let mut dir = self;
        for component in below.components() {
            let Component::Normal(name) = component else {
                return None;
            };
            let name = name.to_str()?;
            dir.refresh(path, listing);
            let index = dir.find(name)?;
            let entry = dir.entries[index];
            if entry.kind != Kind::Dir {
                return None;
            }
            path.push(name);
            dir = &mut dir.subdirs[entry.child as usize];
        }
        Some(dir)
    }

    fn find(&self, name: &str) -> Option<usize> {
        let (mut low, mut high) = (0, self.entries.len());
        while low < high {
            let middle = (low + high) / 2;
            match self.name(middle).cmp(name) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(middle),
            }
        }
        None
    }

    fn walk(
        &mut self,
        path: &mut PathBuf,
        hidden: bool,
        listing: &mut Listing,
        visit: &mut impl FnMut(&Path) -> ControlFlow<()>,
    ) -> ControlFlow<()> {
        self.refresh(path, listing);
        for index in 0..self.entries.len() {
            let entry = self.entries[index];
            let name = name(&self.names, &self.entries, index);
            if !hidden && name.starts_with('.') {
                continue;
            }
            path.push(name);
            let flow = match entry.kind {
                Kind::File => visit(path),
                Kind::Dir => self.subdirs[entry.child as usize].walk(path, hidden, listing, visit),
                Kind::Other => ControlFlow::Continue(()),
            };
            path.pop();
            flow?;
        }
        ControlFlow::Continue(())
    }

    /// Lists the folder again when it changed since it was listed. A folder that is gone lists
    /// nothing.
    fn refresh(&mut self, path: &Path, found: &mut Listing) {
        let read_at = SystemTime::now();
        // A root may be a symlink, which is followed; the folders under it never are.
        let modified = fs::metadata(path).and_then(|meta| meta.modified());
        let Ok(modified) = modified else {
            *self = Dir::default();
            return;
        };
        if self.stamp == Some(modified) {
            return;
        }
        found.clear();
        if let Ok(read) = fs::read_dir(path) {
            for entry in read.flatten() {
                // A name that is not UTF-8 cannot be matched nor shown: it is left out.
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let kind = match entry.file_type() {
                    Ok(kind) if kind.is_file() => Kind::File,
                    Ok(kind) if kind.is_dir() => Kind::Dir,
                    _ => Kind::Other,
                };
                found.push((name, kind));
            }
        }
        found.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        let mut old = std::mem::take(self);
        for (name, kind) in found.drain(..) {
            let child = match kind {
                Kind::Dir => {
                    // A folder listed before keeps its listing: its own time says if it changed.
                    let kept = old
                        .find(&name)
                        .filter(|&index| old.entries[index].kind == Kind::Dir)
                        .map(|index| {
                            std::mem::take(&mut old.subdirs[old.entries[index].child as usize])
                        });
                    self.subdirs.push(kept.unwrap_or_default());
                    (self.subdirs.len() - 1) as u32
                }
                Kind::File | Kind::Other => u32::MAX,
            };
            self.names.push_str(&name);
            self.entries.push(Entry {
                end: self.names.len() as u32,
                kind,
                child,
            });
        }
        let settled = read_at
            .duration_since(modified)
            .is_ok_and(|age| age >= RACY);
        self.stamp = settled.then_some(modified);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(tree: &mut FileTree, start: &Path, hidden: bool) -> Vec<String> {
        let mut found = Vec::new();
        let _ = tree.files(start, Path::new(""), hidden, &mut |path| {
            found.push(path.strip_prefix(start).unwrap().display().to_string());
            ControlFlow::Continue(())
        });
        found.sort();
        found
    }

    fn age(path: &Path) {
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::open(path).unwrap().set_modified(old).unwrap();
    }

    #[test]
    fn a_settled_folder_is_not_read_again_and_a_changed_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/one"), "").unwrap();
        fs::write(root.join(".hidden"), "").unwrap();
        for folder in [root.join("a/b"), root.join("a"), root.to_path_buf()] {
            age(&folder);
        }
        let mut tree = FileTree::default();
        assert_eq!(files(&mut tree, root, true), [".hidden", "a/b/one"]);
        assert_eq!(files(&mut tree, root, false), ["a/b/one"]);

        // A file the listing does not know about, behind the folder's back: the time held, so
        // the listing stands.
        let held = fs::metadata(root.join("a/b")).unwrap().modified().unwrap();
        fs::write(root.join("a/b/two"), "").unwrap();
        fs::File::open(root.join("a/b"))
            .unwrap()
            .set_modified(held)
            .unwrap();
        assert_eq!(files(&mut tree, root, false), ["a/b/one"]);

        // The folder's time moved: it is read again, its neighbours are not.
        fs::write(root.join("a/b/three"), "").unwrap();
        assert_eq!(
            files(&mut tree, root, false),
            ["a/b/one", "a/b/three", "a/b/two"]
        );
        fs::remove_dir_all(root.join("a")).unwrap();
        assert!(files(&mut tree, root, false).is_empty());
    }

    #[test]
    fn a_folder_under_a_root_reuses_its_listing_and_a_symlink_becomes_a_root() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/b/one"), "").unwrap();
        std::os::unix::fs::symlink(root.join("a"), root.join("link")).unwrap();
        let mut tree = FileTree::default();
        assert_eq!(files(&mut tree, root, true), ["a/b/one"]);
        assert_eq!(files(&mut tree, &root.join("a"), true), ["b/one"]);
        assert_eq!(tree.roots.len(), 1);
        assert_eq!(files(&mut tree, &root.join("link"), true), ["b/one"]);
        assert_eq!(tree.roots.len(), 2);

        let mut found = Vec::new();
        let _ = tree.files(root, Path::new("a/b"), true, &mut |path| {
            found.push(path.to_path_buf());
            ControlFlow::Continue(())
        });
        assert_eq!(found, [root.join("a/b/one")]);
        let _ = tree.files(root, Path::new("link/b"), true, &mut |_| {
            panic!("not followed")
        });
        let _ = tree.files(root, Path::new("none"), true, &mut |_| panic!("not there"));
        assert_eq!(tree.roots.len(), 2);
    }

    #[test]
    fn a_visit_that_breaks_stops_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir_all(root.join("a")).unwrap();
        for name in ["a/one", "a/two", "b", "c"] {
            fs::write(root.join(name), "").unwrap();
        }
        let mut tree = FileTree::default();
        let mut seen = 0;
        let flow = tree.files(root, Path::new(""), true, &mut |_| {
            seen += 1;
            match seen {
                2 => ControlFlow::Break(()),
                _ => ControlFlow::Continue(()),
            }
        });
        assert_eq!((flow, seen), (ControlFlow::Break(()), 2));
        assert_eq!(files(&mut tree, root, true), ["a/one", "a/two", "b", "c"]);
    }
}
