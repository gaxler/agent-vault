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

fn canonical_destination(path: &Path) -> Result<PathBuf> {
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

fn is_markdown(path: &Path) -> bool {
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
    exact: HashMap<String, Option<&'a str>>,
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
                .exact
                .entry(stem.clone())
                .and_modify(|value| *value = None)
                .or_insert(Some(path));
            index
                .names
                .entry(file_name(&stem).to_owned())
                .or_default()
                .push(path);
        }
        index
    }

    pub fn resolve(&self, target: &str, source: Option<&'a str>) -> Resolution<'a> {
        if target.is_empty() {
            return source.map_or(Resolution::Missing, Resolution::Found);
        }

        let folder = source
            .and_then(|path| path.rsplit_once('/').map(|(parent, _)| parent))
            .unwrap_or("");
        let relative = target.starts_with("./") || target.starts_with("../");
        let rooted = target.starts_with('/');
        if relative && source.is_none() {
            return Resolution::Missing;
        }
        let Some(path) = normalize(if relative { folder } else { "" }, target) else {
            return Resolution::Missing;
        };
        let stem = without_extension(&path).to_lowercase();

        if rooted
            || relative
            || stem.contains('/')
            || (source.is_none() && is_markdown(Path::new(target)))
        {
            if let Some(result) = self.exact_match(&stem, &path) {
                return result;
            }
            if rooted || relative {
                return Resolution::Missing;
            }
        } else if source.is_some() {
            let nearby = if folder.is_empty() {
                path.clone()
            } else {
                format!("{folder}/{path}")
            };
            if let Some(result) =
                self.exact_match(&without_extension(&nearby).to_lowercase(), &nearby)
            {
                return result;
            }
        }

        let Some(candidates) = self.names.get(file_name(&stem)) else {
            return Resolution::Missing;
        };
        let suffix = format!("/{stem}");
        let mut matches = candidates.iter().copied().filter(|candidate| {
            !stem.contains('/')
                || without_extension(candidate)
                    .to_lowercase()
                    .ends_with(&suffix)
        });
        match (matches.next(), matches.next()) {
            (Some(path), None) => Resolution::Found(path),
            (None, _) => Resolution::Missing,
            _ => Resolution::Ambiguous,
        }
    }

    fn exact_match(&self, stem: &str, original: &str) -> Option<Resolution<'a>> {
        match self.exact.get(stem)? {
            Some(path) => Some(Resolution::Found(path)),
            None => {
                let original = without_extension(original);
                let mut candidates = self
                    .names
                    .get(file_name(stem))?
                    .iter()
                    .copied()
                    .filter(|candidate| without_extension(candidate) == original);
                Some(match (candidates.next(), candidates.next()) {
                    (Some(path), None) => Resolution::Found(path),
                    _ => Resolution::Ambiguous,
                })
            }
        }
    }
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
