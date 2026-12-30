use crate::{
    manifest::{Entry, Plan, check_name},
    work::{Phase, Work},
};
use anyhow::{Context, Result, ensure};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, UNIX_EPOCH},
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Zip,
    TarGz,
}

impl Format {
    pub fn suffix(self) -> &'static str {
        match self {
            Self::Zip => ".zip",
            Self::TarGz => ".tar.gz",
        }
    }

    pub fn filename(self, name: &str) -> Result<String> {
        check_name(name)?;
        let mut file = name.to_owned();
        if !name.to_ascii_lowercase().ends_with(self.suffix()) {
            file.push_str(self.suffix());
        }
        check_name(&file)?;
        Ok(file)
    }
}

pub struct Report {
    pub path: PathBuf,
    pub input: u64,
    pub output: u64,
    pub elapsed: Duration,
}

pub fn create(
    plan: &Plan,
    format: Format,
    level: u8,
    path: &Path,
    work: &mut Work<'_>,
) -> Result<Report> {
    let started = Instant::now();
    ensure!(
        (1..=9).contains(&level),
        "Use a compression level between 1 and 9."
    );
    let destination = plan.destination(path)?;
    plan.recheck(work)?;
    let parent = destination.parent().context("Choose an output folder.")?;
    let mut stage = tempfile::Builder::new()
        .prefix(".rusty-")
        .suffix(".part")
        .tempfile_in(parent)
        .context("Can't create a working file. Choose a writable folder with free space.")?;
    let file = stage.as_file_mut();
    let hashes = write_archive(plan, format, level, file, work)?;
    file.sync_all()
        .context("Couldn't flush the archive to disk.")?;
    file.rewind()?;
    verify(plan, format, file, &hashes, work).context("Verification failed. Archive not saved.")?;
    let output = file.metadata()?.len();
    ensure!(
        plan.destination(path)? == destination,
        "The destination changed. Choose it again."
    );
    work.item(Phase::Publish, "Saving verified archive")?;
    stage
        .persist_noclobber(destination)
        .map_err(|e| e.error)
        .context("Can't publish the archive. Choose a new name or folder.")?;
    Ok(Report {
        path: path.to_owned(),
        input: plan.bytes,
        output,
        elapsed: started.elapsed(),
    })
}

type Hash = [u8; 32];

struct Metered<'a, 'b> {
    data: &'a mut dyn Read,
    work: &'a mut Work<'b>,
    remaining: u64,
    digest: Sha256,
}

impl Read for Metered<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.work.check()?;
        let n = self.data.read(buf)?;
        self.remaining = self
            .remaining
            .checked_sub(n as u64)
            .ok_or_else(|| io::Error::other("More data than expected"))?;
        self.digest.update(&buf[..n]);
        self.work.advance(n as u64)?;
        Ok(n)
    }
}

fn transfer(
    data: &mut dyn Read,
    size: u64,
    work: &mut Work<'_>,
    consume: impl FnOnce(&mut dyn Read) -> Result<()>,
) -> Result<Hash> {
    let mut reader = Metered {
        data,
        work,
        remaining: size,
        digest: Sha256::new(),
    };
    consume(&mut reader)?;
    ensure!(reader.remaining == 0, "Less data than expected.");
    Ok(reader.digest.finalize().into())
}

fn write_entries(
    plan: &Plan,
    work: &mut Work<'_>,
    mut add: impl FnMut(&Entry, &mut dyn Read) -> Result<()>,
) -> Result<Vec<Hash>> {
    let mut hashes = Vec::with_capacity(plan.entries.len());
    for entry in &plan.entries {
        work.item(Phase::Compress, &entry.name)?;
        let mut input: Box<dyn Read> = if entry.folder {
            Box::new(io::empty())
        } else {
            Box::new(entry.open()?)
        };
        let hash = transfer(&mut input, entry.size, work, |reader| add(entry, reader))
            .with_context(|| format!("Can't pack {}", entry.name))?;
        hashes.push(hash);
    }
    Ok(hashes)
}

fn modified(entry: &Entry) -> u64 {
    entry
        .modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn zip_time(entry: &Entry) -> zip::DateTime {
    use time::OffsetDateTime;
    OffsetDateTime::from_unix_timestamp(modified(entry) as i64)
        .ok()
        .and_then(|d| {
            zip::DateTime::from_date_and_time(
                d.year() as u16,
                d.month() as u8,
                d.day(),
                d.hour(),
                d.minute(),
                d.second(),
            )
            .ok()
        })
        .unwrap_or_default()
}

fn write_archive(
    plan: &Plan,
    format: Format,
    level: u8,
    file: &mut File,
    work: &mut Work<'_>,
) -> Result<Vec<Hash>> {
    let writer = BufWriter::with_capacity(128 * 1024, file);
    match format {
        Format::Zip => {
            let mut zip = ZipWriter::new(writer);
            let hashes = write_entries(plan, work, |entry, data| {
                let options = SimpleFileOptions::default().last_modified_time(zip_time(entry));
                if entry.folder {
                    zip.add_directory(&entry.name, options)?;
                } else {
                    let options = options
                        .compression_method(CompressionMethod::Deflated)
                        .compression_level(Some(level.into()))
                        .large_file(entry.size >= 4_000_000_000);
                    zip.start_file(&entry.name, options)?;
                    io::copy(data, &mut zip)?;
                }
                Ok(())
            })?;
            zip.finish()?.flush()?;
            Ok(hashes)
        }
        Format::TarGz => {
            let gzip = GzEncoder::new(writer, Compression::new(level.into()));
            let mut tar = tar::Builder::new(gzip);
            let hashes = write_entries(plan, work, |entry, data| {
                let mut header = tar::Header::new_gnu();
                header.set_size(entry.size);
                header.set_mtime(modified(entry));
                if entry.folder {
                    header.set_entry_type(tar::EntryType::Directory);
                    header.set_mode(0o755);
                } else {
                    header.set_entry_type(tar::EntryType::Regular);
                    header.set_mode(0o644);
                }
                tar.append_data(&mut header, &entry.name, data)?;
                Ok(())
            })?;
            tar.into_inner()?.finish()?.flush()?;
            Ok(hashes)
        }
    }
}

fn check_data(
    data: &mut dyn Read,
    entry: &Entry,
    expected: Hash,
    work: &mut Work<'_>,
) -> Result<()> {
    let hash = transfer(data, entry.size, work, |reader| {
        io::copy(reader, &mut io::sink())?;
        Ok(())
    })?;
    ensure!(hash == expected, "Data mismatch: {}", entry.name);
    Ok(())
}

fn verify(
    plan: &Plan,
    format: Format,
    file: &mut File,
    hashes: &[Hash],
    work: &mut Work<'_>,
) -> Result<()> {
    work.check()?;
    let reader = BufReader::with_capacity(128 * 1024, file);
    match format {
        Format::Zip => {
            let mut zip = ZipArchive::new(reader)?;
            ensure!(zip.len() == plan.entries.len(), "Wrong number of entries.");
            for (index, entry) in plan.entries.iter().enumerate() {
                work.item(Phase::Verify, &entry.name)?;
                let mut stored = zip.by_index(index)?;
                ensure!(
                    stored.name_raw() == entry.name.as_bytes()
                        && stored.enclosed_name().is_some()
                        && !stored.is_symlink()
                        && stored.is_dir() == entry.folder
                        && stored.size() == entry.size,
                    "Entry mismatch: {}",
                    entry.name
                );
                check_data(&mut stored, entry, hashes[index], work)?;
            }
        }
        Format::TarGz => {
            let mut tar = tar::Archive::new(MultiGzDecoder::new(reader));
            let mut entries = tar.entries()?;
            for (index, entry) in plan.entries.iter().enumerate() {
                work.item(Phase::Verify, &entry.name)?;
                let mut stored = entries.next().context("Missing entry.")??;
                let kind = stored.header().entry_type();
                ensure!(
                    stored.path_bytes().as_ref() == entry.name.as_bytes()
                        && stored.size() == entry.size
                        && if entry.folder {
                            kind.is_dir()
                        } else {
                            kind.is_file()
                        },
                    "Entry mismatch: {}",
                    entry.name
                );
                check_data(&mut stored, entry, hashes[index], work)?;
            }
            ensure!(entries.next().is_none(), "Unexpected extra entries.");
            // tar stops at the first zero block; read through the gzip checksum too.
            let mut tail = Vec::new();
            tar.into_inner().take(1025).read_to_end(&mut tail)?;
            ensure!(tail == [0; 512], "Invalid end of archive.");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::Layout;
    use std::{
        fs,
        sync::atomic::{AtomicBool, Ordering},
    };

    fn fixture() -> tempfile::TempDir {
        tempfile::tempdir_in(".").unwrap()
    }

    fn idle<T>(run: impl FnOnce(&mut Work<'_>) -> T) -> T {
        run(&mut Work::new(&AtomicBool::new(false), &mut |_| {}))
    }

    fn preview(paths: &[PathBuf], layout: Layout) -> Result<Plan> {
        idle(|work| Plan::scan(paths, layout, work))
    }

    #[test]
    fn zip_round_trip_preserves_tree_and_sources_and_refuses_replacement() -> Result<()> {
        let dir = fixture();
        let root = fs::canonicalize(dir.path())?;
        let folder = root.join("Bundle");
        let note = root.join("résumé.txt");
        let input = vec![b'X'; 200_000];
        fs::create_dir_all(folder.join("empty"))?;
        fs::write(&note, "hello")?;
        fs::write(folder.join("one.txt"), &input)?;
        let plan = preview(&[note.clone(), folder.clone()], Layout::Folders)?;
        assert_eq!((plan.files, plan.bytes), (2, 200_005));
        let path = root.join("result.zip");
        let report = idle(|work| create(&plan, Format::Zip, 6, &path, work))?;
        assert!(report.output < report.input);
        let bytes = fs::read(&path)?;
        let mut zip = ZipArchive::new(io::Cursor::new(&bytes))?;
        assert_eq!(zip.len(), 4);
        assert!(zip.by_name("Bundle/empty/")?.is_dir());
        let mut contents = vec![];
        zip.by_name("Bundle/one.txt")?.read_to_end(&mut contents)?;
        assert_eq!(contents, input);
        assert_eq!(zip.by_name("résumé.txt")?.size(), 5);
        assert!(idle(|work| create(&plan, Format::Zip, 1, &path, work)).is_err());
        assert_eq!(fs::read(&path)?, bytes);
        assert_eq!(fs::read(folder.join("one.txt"))?, input);
        assert_eq!(fs::read(note)?, b"hello");
        Ok(())
    }

    #[test]
    fn tar_gz_preserves_long_names_and_detects_truncated_checksum() -> Result<()> {
        let dir = fixture();
        let root = fs::canonicalize(dir.path())?;
        let folder = root.join("Documents");
        let filename = format!("{}.txt", "hello".repeat(22));
        fs::create_dir_all(folder.join("empty"))?;
        fs::write(folder.join(&filename), b"sample")?;
        let plan = preview(&[folder], Layout::Folders)?;
        let path = root.join("out.tar.gz");
        idle(|work| create(&plan, Format::TarGz, 9, &path, work))?;
        let mut tar = tar::Archive::new(MultiGzDecoder::new(File::open(&path)?));
        let mut contents = vec![];
        for file in tar.entries()? {
            let mut file = file?;
            if file.header().entry_type().is_file() {
                assert_eq!(
                    file.path_bytes().as_ref(),
                    format!("Documents/{filename}").as_bytes()
                );
                file.read_to_end(&mut contents)?;
            }
        }
        assert_eq!(contents, b"sample");
        let mut file = tempfile::tempfile_in(&root)?;
        let hashes = idle(|work| write_archive(&plan, Format::TarGz, 1, &mut file, work))?;
        file.set_len(file.metadata()?.len() - 3)?;
        file.rewind()?;
        assert!(idle(|work| verify(&plan, Format::TarGz, &mut file, &hashes, work)).is_err());
        Ok(())
    }

    #[test]
    fn flatten_keeps_basenames_but_rejects_case_collisions_and_overlap() -> Result<()> {
        let dir = fixture();
        let root = fs::canonicalize(dir.path())?;
        let left = root.join("north");
        let right = root.join("south");
        fs::create_dir_all(left.join("empty"))?;
        fs::create_dir(&right)?;
        fs::write(left.join("file.txt"), b"a")?;
        let plan = preview(std::slice::from_ref(&left), Layout::Flat)?;
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(plan.entries[0].name, "file.txt");
        fs::write(right.join("FILE.txt"), b"b")?;
        assert!(preview(&[left.clone(), right.clone()], Layout::Flat).is_err());
        assert!(preview(&[left.clone(), right], Layout::Folders).is_ok());
        assert!(preview(&[left.clone(), left.join("file.txt")], Layout::Folders).is_err());
        assert!(
            plan.destination(&left.join("empty").join("self.zip"))
                .is_err()
        );
        assert!(plan.destination(&left.join("file.txt")).is_err());
        Ok(())
    }

    #[test]
    fn rejects_ambiguous_or_escaping_windows_names() {
        for name in [
            "",
            ".",
            "..",
            "NUL.zip",
            "cOn .txt",
            "COM1",
            "lpt².zip",
            " C.",
            "archive ",
            r"..\x",
            "a/b",
            "file:stream",
            "a\u{202e}exe",
            "c:\\file",
            r"\\host\share",
            "x\0y",
        ] {
            assert!(Format::Zip.filename(name).is_err(), "accepted {name:?}");
        }
        assert_eq!(Format::TarGz.filename("my.file").unwrap(), "my.file.tar.gz");
        assert_eq!(Format::Zip.filename("Photos.ZIP").unwrap(), "Photos.ZIP");
    }

    #[test]
    fn stale_preview_cancel_and_late_collision_never_publish_a_partial_archive() -> Result<()> {
        let dir = fixture();
        let root = fs::canonicalize(dir.path())?;
        let source = root.join("input.txt");
        let output = root.join("output.zip");
        fs::write(&source, b"before")?;
        let old = preview(std::slice::from_ref(&source), Layout::Folders)?;
        fs::write(&source, b"after the preview")?;
        assert!(idle(|work| create(&old, Format::Zip, 6, &output, work)).is_err());
        let plan = preview(std::slice::from_ref(&source), Layout::Folders)?;
        for phase in [Phase::Compress, Phase::Verify, Phase::Publish] {
            let stop = AtomicBool::new(false);
            let mut callback = |p: crate::work::Progress| {
                if p.phase == phase {
                    stop.store(true, Ordering::Relaxed);
                }
            };
            assert!(
                create(
                    &plan,
                    Format::Zip,
                    6,
                    &output,
                    &mut Work::new(&stop, &mut callback)
                )
                .is_err()
            );
            assert!(stop.load(Ordering::Relaxed));
            assert_eq!(fs::read_dir(&root)?.count(), 1);
        }
        let mut collide = |p: crate::work::Progress| {
            if p.phase == Phase::Publish {
                fs::write(&output, b"someone else's file").unwrap();
            }
        };
        assert!(
            create(
                &plan,
                Format::Zip,
                6,
                &output,
                &mut Work::new(&AtomicBool::new(false), &mut collide)
            )
            .is_err()
        );
        assert_eq!(fs::read(&output)?, b"someone else's file");
        assert_eq!(fs::read(&source)?, b"after the preview");
        assert_eq!(fs::read_dir(&root)?.count(), 2);
        Ok(())
    }

    #[test]
    fn links_in_sources_and_output_ancestors_are_not_followed() -> Result<()> {
        let dir = fixture();
        let root = fs::canonicalize(dir.path())?;
        let folder = root.join("Folder");
        fs::create_dir(&folder)?;
        let source = folder.join("file");
        fs::write(&source, b"content")?;
        let plan = preview(std::slice::from_ref(&source), Layout::Folders)?;
        let link = folder.join("cycle");
        if let Err(e) = std::os::windows::fs::symlink_dir(&folder, &link) {
            // Standard Windows accounts may not have permission to create links.
            if e.raw_os_error() == Some(1314) {
                return Ok(());
            }
            return Err(e.into());
        }
        assert!(preview(&[folder], Layout::Folders).is_err());
        assert!(preview(&[link.join("file")], Layout::Folders).is_err());
        assert!(plan.destination(&link.join("output.zip")).is_err());
        Ok(())
    }
}
