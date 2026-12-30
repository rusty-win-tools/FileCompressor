use crate::work::{Phase, Work};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs::{self, File, Metadata, OpenOptions},
    io,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf, Prefix},
    time::SystemTime,
};
use unicode_normalization::UnicodeNormalization;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
};

pub const MAX_ROOTS: usize = 2_048;
const MAX_ITEMS: usize = 100_000;
const MAX_NAMES: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Folders,
    Flat,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub source: PathBuf,
    pub name: String,
    pub folder: bool,
    pub size: u64,
    pub modified: SystemTime,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Plan {
    pub entries: Vec<Entry>,
    pub bytes: u64,
    pub files: usize,
    roots: Vec<PathBuf>,
    folders: Vec<String>,
    layout: Layout,
}

/// A single Windows-safe component for archive entries and the output name.
pub fn check_name(name: &str) -> Result<()> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end()
        .to_uppercase();
    let device = matches!(
        stem.as_str(),
        "AUX" | "PRN" | "NUL" | "CON" | "CONIN$" | "CONOUT$" | "CLOCK$"
    ) || stem
        .strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|s| s.chars().count() == 1 && "0123456789¹²³".contains(s));
    ensure!(
        !name.is_empty()
            && !name.ends_with([' ', '.'])
            && !device
            && name.encode_utf16().count() <= 255
            && !name.chars().any(|c| c.is_control()
                || r#"\/:*?"<>|"#.contains(c)
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')),
        "Use a single Windows-safe name without a trailing space or dot, reserved device name, or path separators."
    );
    Ok(())
}

fn component(path: &Path) -> Result<&str> {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .context("Choose a named folder or file, not a drive or a non-Unicode name.")?;
    check_name(name).with_context(|| format!("Unsafe name: {}", path.display()))?;
    Ok(name)
}

fn ordinary(meta: &Metadata, path: &Path) -> Result<()> {
    ensure!(
        meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && !meta.is_symlink(),
        "Links, junctions and other reparse points aren't followed. Remove this selection or choose a regular local copy: {}",
        path.display()
    );
    ensure!(
        meta.is_file() || meta.is_dir(),
        "Not a regular file or folder: {}",
        path.display()
    );
    Ok(())
}

fn inspect(path: &Path) -> Result<Metadata> {
    let meta =
        fs::symlink_metadata(path).with_context(|| format!("Can't inspect {}", path.display()))?;
    ordinary(&meta, path)?;
    Ok(meta)
}

fn check_ancestors(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute()
            && matches!(path.components().next(), Some(Component::Prefix(p))
                if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
            && !path
                .components()
                .any(|part| matches!(part, Component::ParentDir)),
        "Choose an absolute drive path without '..', not a network or device path."
    );
    let parents: Vec<_> = path.ancestors().skip(1).collect();
    for parent in parents.into_iter().rev() {
        inspect(parent)?;
    }
    Ok(())
}

fn key(path: &Path) -> Result<String> {
    let real =
        fs::canonicalize(path).with_context(|| format!("Can't locate {}", path.display()))?;
    // A separator boundary distinguishes C:\Work from C:\Workshop.
    let canonical = real.to_str().context("A path isn't valid Unicode.")?;
    Ok(format!(
        "{}\\",
        canonical.trim_end_matches('\\').to_uppercase()
    ))
}

impl Entry {
    pub fn open(&self) -> Result<File> {
        check_ancestors(&self.source)?;
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&self.source)
            .with_context(|| format!("Can't read {}. Is it in use?", self.source.display()))?;
        let meta = file.metadata()?;
        ordinary(&meta, &self.source)?;
        ensure!(
            meta.is_file() && meta.len() == self.size && meta.modified()? == self.modified,
            "{} changed. Refresh the selection and try again.",
            self.source.display()
        );
        Ok(file)
    }
}

impl Plan {
    pub fn scan(roots: &[PathBuf], layout: Layout, work: &mut Work<'_>) -> Result<Self> {
        ensure!(
            (1..=MAX_ROOTS).contains(&roots.len()),
            "Choose between 1 and {MAX_ROOTS} files or folders."
        );
        let mut plan = Self {
            roots: roots.to_vec(),
            folders: Vec::new(),
            layout,
            entries: Vec::new(),
            files: 0,
            bytes: 0,
        };
        let mut paths = Vec::new();
        for path in roots {
            work.check()?;
            component(path)?;
            check_ancestors(path)?;
            let folder = inspect(path)?.is_dir();
            let id = key(path)?;
            if folder {
                plan.folders.push(id.clone());
            }
            paths.push(id);
        }
        paths.sort_unstable();
        ensure!(
            !paths.windows(2).any(|pair| pair[1].starts_with(&pair[0])),
            "Selections overlap. Remove duplicate items or items already included in a selected folder."
        );
        let mut scan = Scan {
            plan: &mut plan,
            seen: HashMap::new(),
            visited: 0,
            name_bytes: 0,
        };
        for path in roots {
            scan.walk(path, "", 1, work)?;
        }
        ensure!(
            !plan.entries.is_empty(),
            "No files found. Choose Keep folders to include empty folders."
        );
        plan.entries.sort_unstable_by(|a, b| a.name.cmp(&b.name));
        Ok(plan)
    }

    pub fn recheck(&self, work: &mut Work<'_>) -> Result<()> {
        let current = Self::scan(&self.roots, self.layout, work)?;
        ensure!(
            *self == current,
            "The selection has changed since the preview. Refresh, review the contents and try again."
        );
        Ok(())
    }

    pub fn destination(&self, path: &Path) -> Result<PathBuf> {
        let name = component(path)?;
        let parent = path.parent().context("Choose a destination folder.")?;
        check_ancestors(parent)?;
        ensure!(inspect(parent)?.is_dir(), "Choose a destination folder.");
        let id = key(parent)?;
        ensure!(
            !self.folders.iter().any(|folder| id.starts_with(folder)),
            "Save outside every selected folder to avoid including the archive in itself."
        );
        let out = fs::canonicalize(parent)?.join(name);
        match fs::symlink_metadata(&out) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(out),
            Ok(_) => bail!(
                "{} already exists. Choose a new archive name or folder.",
                path.display()
            ),
            Err(e) => Err(e).context("Can't check the destination. Choose a writable folder."),
        }
    }
}

struct Scan<'a> {
    plan: &'a mut Plan,
    seen: HashMap<String, usize>,
    visited: usize,
    name_bytes: usize,
}

impl Scan<'_> {
    fn walk(
        &mut self,
        source: &Path,
        parent: &str,
        depth: usize,
        work: &mut Work<'_>,
    ) -> Result<()> {
        self.visited += 1;
        ensure!(
            self.visited <= MAX_ITEMS,
            "Choose fewer than {MAX_ITEMS} items, including nested folders."
        );
        ensure!(
            depth <= 64,
            "Folder depth exceeds 64. Choose a smaller subtree."
        );
        let leaf = component(source)?;
        let mut name = if self.plan.layout == Layout::Folders {
            format!("{parent}{leaf}")
        } else {
            leaf.to_owned()
        };
        work.item(Phase::Scan, &name)?;
        let meta = inspect(source)?;
        let folder = meta.is_dir();
        if !folder || self.plan.layout == Layout::Folders {
            self.name_bytes += source.as_os_str().len() + name.len();
            ensure!(
                name.len() <= 2048 && self.name_bytes <= MAX_NAMES,
                "Paths are too long for one archive. Select a smaller subtree."
            );
            let normalized = name.nfc().collect::<String>().to_uppercase();
            if let Some(index) = self.seen.insert(normalized, self.plan.entries.len()) {
                bail!(
                    "Two items would use “{name}”: {} and {}. Keep folders, rename one item or remove a selection.",
                    self.plan.entries[index].source.display(),
                    source.display()
                );
            }
            if folder {
                name.push('/');
            }
            let size = if folder { 0 } else { meta.len() };
            self.plan.bytes = self
                .plan
                .bytes
                .checked_add(size)
                .context("Selection is too large.")?;
            self.plan.files += usize::from(!folder);
            self.plan.entries.push(Entry {
                source: source.to_owned(),
                name: name.clone(),
                size,
                folder,
                modified: meta.modified()?,
            });
            work.advance(size)?;
        }
        if folder {
            let children =
                fs::read_dir(source).with_context(|| format!("Can't list {}", source.display()))?;
            for child in children {
                let child =
                    child.with_context(|| format!("Can't read a name in {}", source.display()))?;
                self.walk(&child.path(), &name, depth + 1, work)?;
            }
        }
        Ok(())
    }
}
