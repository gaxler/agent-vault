use std::collections::HashMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

pub struct Vault {
    pub root: PathBuf,
    pub database: PathBuf,
    pub identity: String,
}

impl Vault {
    pub fn open(path: &Path, database: Option<PathBuf>) -> Result<Self> {
        let root = path
            .canonicalize()
            .with_context(|| format!("opening vault {}", path.display()))?;
        ensure!(root.is_dir(), "vault must be a directory");
        let identity = format!("{:x}", Sha256::digest(root.as_os_str().as_encoded_bytes()));
        let database = match database {
            Some(path) => path,
            None => dirs::cache_dir()
                .context("no cache directory available; specify --db")?
                .join("obsidian-cli")
                .join(format!("{identity}.sqlite3")),
        };
        let database = canonical_destination(&std::path::absolute(database)?)?;
        ensure!(
            !database.starts_with(&root),
            "index database must be outside the vault"
        );
        Ok(Self {
            root,
            database,
            identity,
        })
    }

    pub fn model_cache(&self, revision: &str) -> Result<PathBuf> {
        let cache = self
            .database
            .parent()
            .context("missing parent for index database")?
            .join("obsidian-cli-models")
            .join(revision);
        let cache = canonical_destination(&cache)?;
        ensure!(
            !cache.starts_with(&self.root),
            "model cache must be outside the vault"
        );
        Ok(cache)
    }

    pub fn note_paths(&self) -> Result<Vec<String>> {
        let mut paths = Vec::new();
        for entry in WalkDir::new(&self.root).into_iter().filter_entry(|entry| {
            entry.depth() == 0 || !entry.file_name().to_string_lossy().starts_with('.')
        }) {
            let entry = entry.with_context(|| format!("scanning {}", self.root.display()))?;
            if entry.file_type().is_file() && is_markdown(entry.path()) {
                let relative = entry.path().strip_prefix(&self.root)?;
                let path = relative
                    .iter()
                    .map(|part| part.to_str().context("note paths must be UTF-8"))
                    .collect::<Result<Vec<_>>>()?
                    .join("/");
                paths.push(path);
            }
        }
        paths.sort();
        Ok(paths)
    }
}

pub(crate) fn canonical_destination(path: &Path) -> Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(_) => path
            .canonicalize()
            .with_context(|| format!("resolving {}", path.display())),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = path.parent().context("missing parent for index database")?;
            let name = path.file_name().context("invalid index database path")?;
            Ok(canonical_destination(parent)?.join(name))
        }
        Err(err) => Err(err).with_context(|| format!("resolving {}", path.display())),
    }
}

pub(crate) fn is_markdown(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
}

pub fn split_target(target: &str) -> (&str, Option<&str>) {
    target
        .trim()
        .split_once('#')
        .map_or((target.trim(), None), |(path, fragment)| {
            (path.trim(), Some(fragment.trim()))
        })
}

#[derive(Debug)]
pub enum Resolution<'a> {
    Found(&'a str),
    Missing,
    Ambiguous,
}

pub struct NotePaths<'a> {
    exact: HashMap<String, Vec<&'a str>>,
    names: HashMap<String, Vec<&'a str>>,
}

impl<'a> NotePaths<'a> {
    pub fn new(paths: impl IntoIterator<Item = &'a str>) -> Self {
        let mut index = Self {
            exact: HashMap::new(),
            names: HashMap::new(),
        };
        for path in paths {
            let stem = without_extension(path).to_lowercase();
            index
                .names
                .entry(file_name(&stem).to_owned())
                .or_default()
                .push(path);
            index.exact.entry(stem).or_default().push(path);
        }
        index
    }

    pub fn lookup_key(target: &str, source: &str) -> Option<String> {
        // A fragment-only link depends on its own note, which is removed with the link.
        if target.is_empty() {
            return None;
        }
        target_path(target, Some(source)).map(|(path, _)| note_key(&path))
    }

    pub fn resolve(&self, target: &str, source: Option<&str>) -> Resolution<'a> {
        if target.is_empty() {
            return source
                .and_then(|source| {
                    self.exact
                        .get(&without_extension(source).to_lowercase())
                        .and_then(|paths| paths.iter().copied().find(|path| *path == source))
                })
                .map_or(Resolution::Missing, Resolution::Found);
        }
        let Some((path, anchored)) = target_path(target, source) else {
            return Resolution::Missing;
        };
        let stem = without_extension(&path).to_lowercase();

        if anchored || source.is_some() || stem.contains('/') || is_markdown(Path::new(target)) {
            if let Some(paths) = self.exact.get(&stem) {
                return match source {
                    Some(_) => best_candidate(paths.iter().copied(), ""),
                    None if paths.len() == 1 => Resolution::Found(paths[0]),
                    None => match unique(paths.iter().copied().filter(|candidate| {
                        without_extension(candidate) == without_extension(&path)
                    })) {
                        Resolution::Missing => Resolution::Ambiguous,
                        result => result,
                    },
                };
            }
            if anchored {
                return Resolution::Missing;
            }
        }

        let Some(candidates) = self.names.get(file_name(&stem)) else {
            return Resolution::Missing;
        };
        let suffix = format!("/{stem}");
        let matches = candidates.iter().copied().filter(|candidate| {
            !stem.contains('/')
                || without_extension(candidate)
                    .to_lowercase()
                    .ends_with(&suffix)
        });
        match source {
            Some(source) => best_candidate(matches, source),
            None => unique(matches),
        }
    }
}

pub fn note_key(path: &str) -> String {
    file_name(without_extension(path)).to_lowercase()
}

fn target_path(target: &str, source: Option<&str>) -> Option<(String, bool)> {
    let relative = target.starts_with("./") || target.starts_with("../");
    let folder = if relative { parent(source?) } else { "" };
    normalize(folder, target).map(|path| (path, relative || target.starts_with('/')))
}

fn unique<'a>(mut candidates: impl Iterator<Item = &'a str>) -> Resolution<'a> {
    match (candidates.next(), candidates.next()) {
        (Some(path), None) => Resolution::Found(path),
        (None, _) => Resolution::Missing,
        _ => Resolution::Ambiguous,
    }
}

fn best_candidate<'a>(candidates: impl Iterator<Item = &'a str>, source: &str) -> Resolution<'a> {
    candidates
        .min_by(|a, b| {
            folder_distance(source, a)
                .cmp(&folder_distance(source, b))
                .then_with(|| natord::compare_ignore_case(a, b))
                .then_with(|| a.cmp(b))
        })
        .map_or(Resolution::Missing, Resolution::Found)
}

fn folder_distance(source: &str, target: &str) -> usize {
    let source = parent(source).split_terminator('/');
    let target = parent(target).split_terminator('/');
    let shared = source
        .clone()
        .zip(target.clone())
        .take_while(|(a, b)| a == b)
        .count();
    source.count() + target.count() - 2 * shared
}

fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(parent, _)| parent)
}

fn normalize(folder: &str, target: &str) -> Option<String> {
    let mut parts: Vec<_> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in Path::new(target.trim_start_matches('/')).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                parts.pop()?;
            }
            Component::Normal(name) => parts.push(name.to_str()?),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

fn without_extension(path: &str) -> &str {
    if is_markdown(Path::new(path)) {
        &path[..path.len() - 3]
    } else {
        path
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}
