//! The resource reader the OptiFine features scan: a pack folder, or an in-memory index of
//! named files. Names are relative to the pack root, `/`-separated, and never leave it.
//!
//! Starling reads packs through `horizon_assets::resource_source`, which also opens zips in
//! place. This branch merges its packs into one folder before anything reads them, so the
//! folder and index halves of that interface are all the features need.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One named file of an [`ResourceSource::indexed`] source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resource(Arc<[u8]>);

impl Resource {
    pub fn bytes(bytes: Vec<u8>) -> Self {
        Self(bytes.into())
    }
}

#[derive(Debug)]
enum Storage {
    Directory(PathBuf),
    Index(BTreeMap<String, Resource>),
}

/// A pack folder or an index of files, looked up and listed by relative name.
#[derive(Clone, Debug)]
pub struct ResourceSource(Arc<Storage>);

/// Whether `name` is a plain relative name that stays inside the source.
pub fn stays_inside(name: &str) -> bool {
    !name.contains([':', '\0', '\\'])
        && name
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn prefix_inside(prefix: &str) -> bool {
    prefix.is_empty() || stays_inside(prefix.trim_end_matches('/'))
}

fn unsafe_name() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsafe resource name")
}

fn too_large() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "resource exceeds the size limit",
    )
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>, active: &mut BTreeSet<PathBuf>) {
    let Ok(canonical) = fs::canonicalize(dir) else {
        return;
    };
    if !active.insert(canonical.clone()) {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        active.remove(&canonical);
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let directory = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => path.is_dir(),
        };
        if directory {
            walk(root, &path, out, active);
        } else if let Ok(relative) = path.strip_prefix(root) {
            let name = relative.to_string_lossy().replace('\\', "/");
            if stays_inside(&name) {
                out.push(name);
            }
        }
    }
    active.remove(&canonical);
}

impl ResourceSource {
    pub fn directory(root: PathBuf) -> Self {
        Self(Arc::new(Storage::Directory(root)))
    }

    pub fn indexed(files: BTreeMap<String, Resource>) -> Self {
        Self(Arc::new(Storage::Index(files)))
    }

    /// The folder this source reads, if it is one.
    pub fn folder(&self) -> Option<&Path> {
        match self.0.as_ref() {
            Storage::Directory(root) => Some(root),
            Storage::Index(_) => None,
        }
    }

    pub fn read(&self, name: &str) -> io::Result<Vec<u8>> {
        if !stays_inside(name) {
            return Err(unsafe_name());
        }
        match self.0.as_ref() {
            Storage::Directory(root) => fs::read(root.join(name)),
            Storage::Index(files) => files
                .get(name)
                .map(|r| r.0.to_vec())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, name.to_owned())),
        }
    }

    pub fn read_to_string(&self, name: &str) -> io::Result<String> {
        String::from_utf8(self.read(name)?)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
    }

    /// The whole resource, only when it is at most `max` bytes.
    pub fn read_limited(&self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        if !stays_inside(name) {
            return Err(unsafe_name());
        }
        let bytes = match self.0.as_ref() {
            Storage::Directory(root) => {
                let mut bytes = Vec::new();
                fs::File::open(root.join(name))?
                    .take(max.saturating_add(1))
                    .read_to_end(&mut bytes)?;
                bytes
            }
            Storage::Index(files) => match files.get(name) {
                Some(r) if r.0.len() as u64 <= max => r.0.to_vec(),
                Some(_) => return Err(too_large()),
                None => return Err(io::Error::new(io::ErrorKind::NotFound, name.to_owned())),
            },
        };
        if bytes.len() as u64 > max {
            return Err(too_large());
        }
        Ok(bytes)
    }

    pub fn contains(&self, name: &str) -> bool {
        if !stays_inside(name) {
            return false;
        }
        match self.0.as_ref() {
            Storage::Directory(root) => root.join(name).is_file(),
            Storage::Index(files) => files.contains_key(name),
        }
    }

    /// File names from the root that start with `prefix`, in name order. A directory prefix
    /// ends with `/`.
    pub fn list(&self, prefix: &str) -> Vec<String> {
        if !prefix_inside(prefix) {
            return Vec::new();
        }
        match self.0.as_ref() {
            Storage::Directory(root) => {
                let directory = if prefix.ends_with('/') || prefix.is_empty() {
                    prefix
                } else {
                    prefix.rsplit_once('/').map_or("", |(parent, _)| parent)
                };
                let mut out = Vec::new();
                walk(root, &root.join(directory), &mut out, &mut BTreeSet::new());
                out.retain(|name| name.starts_with(prefix));
                out.sort();
                out
            }
            Storage::Index(files) => files
                .range(prefix.to_owned()..)
                .map_while(|(name, _)| name.starts_with(prefix).then(|| name.clone()))
                .collect(),
        }
    }

    /// The files of `top/<namespace>/<kind>/` for every namespace and each of `kinds`.
    pub fn list_under(&self, top: &str, kinds: &[&str]) -> Vec<String> {
        if !stays_inside(top) || kinds.iter().any(|kind| !stays_inside(kind)) {
            return Vec::new();
        }
        let mut out: Vec<String> = self
            .namespaces(top)
            .into_iter()
            .flat_map(|namespace| {
                kinds
                    .iter()
                    .flat_map(|kind| self.list(&format!("{top}/{namespace}/{kind}/")))
                    .collect::<Vec<_>>()
            })
            .collect();
        out.sort();
        out
    }

    /// The namespace folders under `top`, in name order.
    pub fn namespaces(&self, top: &str) -> Vec<String> {
        if !stays_inside(top) {
            return Vec::new();
        }
        match self.0.as_ref() {
            Storage::Directory(root) => {
                let mut names: Vec<_> = fs::read_dir(root.join(top))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|entry| entry.path().is_dir())
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect();
                names.sort();
                names
            }
            Storage::Index(files) => files
                .keys()
                .filter_map(|name| {
                    name.strip_prefix(top)?
                        .strip_prefix('/')?
                        .split_once('/')
                        .map(|(namespace, _)| namespace.to_owned())
                })
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn index(names: &[&str]) -> ResourceSource {
        ResourceSource::indexed(
            names
                .iter()
                .map(|n| (n.to_string(), Resource::bytes(n.as_bytes().to_vec())))
                .collect(),
        )
    }

    #[test]
    fn folders_and_indexes_list_and_read_alike() {
        let names = [
            "assets/minecraft/optifine/ctm/a.properties",
            "assets/minecraft/optifine/ctm/glass/b.properties",
            "assets/other/optifine/cit/c.properties",
            "pack.mcmeta",
        ];
        let root =
            std::env::temp_dir().join(format!("horizon-optifine-source-{}", std::process::id()));
        for name in names {
            let path = root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, name).unwrap();
        }
        for source in [ResourceSource::directory(root.clone()), index(&names)] {
            assert_eq!(
                source.list("assets/minecraft/optifine/ctm/"),
                names[..2].to_vec()
            );
            assert_eq!(source.namespaces("assets"), ["minecraft", "other"]);
            assert_eq!(
                source.list_under("assets", &["optifine"]),
                names[..3].to_vec()
            );
            assert!(source.contains("pack.mcmeta"));
            assert!(!source.contains("../pack.mcmeta"));
            assert_eq!(source.read_to_string("pack.mcmeta").unwrap(), "pack.mcmeta");
            assert!(source.read_limited("pack.mcmeta", 11).is_ok());
            assert!(source.read_limited("pack.mcmeta", 10).is_err());
            assert!(source.read("../x").is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
