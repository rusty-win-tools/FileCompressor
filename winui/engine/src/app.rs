use anyhow::{Context, Result, ensure};
use rusty_filecompressor_engine::{
    archive::{self, Format, Report},
    manifest::{Layout, MAX_ROOTS, Plan, check_name},
    work::{Phase, Progress, Work},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Component, Path, PathBuf, Prefix},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
enum Command {
    Scan {
        roots: Vec<PathBuf>,
        flat: bool,
    },
    Browse {
        revision: u64,
        query: String,
        offset: usize,
        #[serde(default)]
        order: Order,
        #[serde(default)]
        files: bool,
    },
    Review {
        revision: u64,
        directory: PathBuf,
        name: String,
        tar: bool,
        level: u8,
    },
    Create {
        token: u64,
    },
    Status,
    Cancel,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Order {
    #[default]
    Path,
    Largest,
    Modified,
}

struct Destination {
    token: u64,
    path: PathBuf,
    format: Format,
    level: u8,
}

enum ResultKind {
    Scanned(Plan),
    Saved(Report),
}

struct Job {
    saving: bool,
    cancel: Arc<AtomicBool>,
    progress: Arc<Mutex<Progress>>,
    worker: JoinHandle<Result<ResultKind>>,
}

#[derive(Default)]
pub struct Engine {
    revision: u64,
    token: u64,
    plan: Option<Arc<Plan>>,
    destination: Option<Destination>,
    job: Option<Job>,
}

impl Drop for Engine {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.store(true, Ordering::Relaxed);
            let _ = job.worker.join();
        }
    }
}

fn local(path: &Path) -> Result<()> {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        anyhow::bail!("Select a full local path.");
    };
    let Prefix::Disk(drive) = prefix.kind() else {
        anyhow::bail!("Network and device paths aren't supported.");
    };
    ensure!(
        parts.next() == Some(Component::RootDir),
        "Select a full drive path."
    );
    for part in parts {
        ensure!(
            matches!(part, Component::Normal(_)),
            "Do not use parent traversal."
        );
        check_name(part.as_os_str().to_str().context("Non-Unicode path")?)?;
    }
    let root = [u16::from(drive), 58, 92, 0];
    // Fixed/removable drives, optical drives and RAM disks only.
    let kind = unsafe { windows_sys::Win32::Storage::FileSystem::GetDriveTypeW(root.as_ptr()) };
    ensure!(
        matches!(kind, 2 | 3 | 5 | 6),
        "Use a local drive: {}",
        path.display()
    );
    Ok(())
}

impl Engine {
    pub fn handle(&mut self, request: &Value) -> Result<Value> {
        let command = serde_json::from_value(request.clone())?;
        match command {
            Command::Cancel => {
                self.destination = None;
                if let Some(job) = &self.job {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                return Ok(json!(true));
            }
            Command::Status => return self.status(),
            _ => ensure!(self.job.is_none(), "Wait for the current operation."),
        }
        let pending = self.destination.take();
        match command {
            Command::Scan { roots, flat } => {
                ensure!(
                    (1..=MAX_ROOTS).contains(&roots.len()),
                    "Select 1 to {MAX_ROOTS} local files or folders."
                );
                for path in &roots {
                    local(path)?;
                }
                let layout = if flat { Layout::Flat } else { Layout::Folders };
                self.start(false, move |work| {
                    Plan::scan(&roots, layout, work).map(ResultKind::Scanned)
                })
            }
            Command::Browse {
                revision,
                query,
                offset,
                order,
                files,
            } => {
                let plan = self.current(revision)?;
                let needle = query.trim().to_lowercase();
                let mut matches = plan
                    .entries
                    .iter()
                    .filter(|entry| {
                        (!files || !entry.folder)
                            && (needle.is_empty() || entry.name.to_lowercase().contains(&needle))
                    })
                    .collect::<Vec<_>>();
                match order {
                    Order::Path => (),
                    Order::Largest => matches.sort_by_key(|entry| std::cmp::Reverse(entry.size)),
                    Order::Modified => {
                        matches.sort_by_key(|entry| std::cmp::Reverse(entry.modified))
                    }
                }
                let bytes: u64 = matches.iter().map(|entry| entry.size).sum();
                let rows = matches.iter().skip(offset).take(100).map(|item| {
                    let modified = item.modified.duration_since(std::time::UNIX_EPOCH).ok()
                        .and_then(|duration| time::OffsetDateTime::from_unix_timestamp(duration.as_secs() as i64).ok())
                        .map(|stamp| format!("{} {:02}:{:02} UTC", stamp.date(), stamp.hour(), stamp.minute()));
                    json!({"name":item.name,"source":item.source,"size":item.size,"folder":item.folder,
                        "modified":modified})
                }).collect::<Vec<_>>();
                Ok(json!({"matches":matches.len(),"bytes":bytes,"rows":rows}))
            }
            Command::Review {
                revision,
                directory,
                name,
                tar,
                level,
            } => {
                let plan = self.current(revision)?;
                ensure!(
                    (1..=9).contains(&level),
                    "Choose a compression level from 1 to 9."
                );
                let format = if tar { Format::TarGz } else { Format::Zip };
                let path = directory.join(format.filename(&name)?);
                local(&path)?;
                plan.destination(&path)?;
                self.token += 1;
                let reply = json!({"token":self.token,"path":path,"files":plan.files,
                    "folders":plan.entries.len()-plan.files,"bytes":plan.bytes});
                self.destination = Some(Destination {
                    token: self.token,
                    path,
                    format,
                    level,
                });
                Ok(reply)
            }
            Command::Create { token } => {
                let output = pending
                    .filter(|out| out.token == token)
                    .context("Review the archive and destination before creating it.")?;
                let plan = self.current(self.revision)?;
                self.start(true, move |work| {
                    archive::create(&plan, output.format, output.level, &output.path, work)
                        .map(ResultKind::Saved)
                })
            }
            Command::Status | Command::Cancel => unreachable!(),
        }
    }

    fn current(&self, revision: u64) -> Result<Arc<Plan>> {
        ensure!(
            revision == self.revision,
            "The preview changed. Scan the sources again."
        );
        self.plan.clone().context("Preview your selection first.")
    }

    fn start(
        &mut self,
        saving: bool,
        run: impl FnOnce(&mut Work<'_>) -> Result<ResultKind> + Send + 'static,
    ) -> Result<Value> {
        let cancel = Arc::new(AtomicBool::new(false));
        let stop = cancel.clone();
        let progress = Arc::new(Mutex::new(Progress::default()));
        let updates = progress.clone();
        let worker = thread::Builder::new().spawn(move || {
            run(&mut Work::new(&stop, &mut |p| {
                if let Ok(mut current) = updates.lock() {
                    *current = p;
                }
            }))
        })?;
        self.job = Some(Job {
            saving,
            cancel,
            progress,
            worker,
        });
        Ok(json!(true))
    }

    fn status(&mut self) -> Result<Value> {
        let job = self.job.as_ref().context("No active operation.")?;
        if job.worker.is_finished() {
            return self.finish();
        }
        let progress = job
            .progress
            .lock()
            .map_err(|_| anyhow::anyhow!("Progress unavailable."))?;
        let phase = match progress.phase {
            Phase::Scan if job.saving => "Checking for changes",
            Phase::Scan => "Reading sources",
            Phase::Compress => "Compressing",
            Phase::Verify => "Verifying",
            Phase::Publish => "Saving",
        };
        let percent = self.plan.as_ref().and_then(|plan| {
            let fraction = (progress.bytes as f64 + progress.count as f64)
                / (plan.bytes as f64 + plan.entries.len() as f64);
            match progress.phase {
                Phase::Compress => Some(fraction * 50.0),
                Phase::Verify => Some(50.0 + fraction * 50.0),
                Phase::Publish => Some(100.0),
                Phase::Scan => None,
            }
        });
        Ok(
            json!({"running":true,"phase":phase,"item":progress.item,"count":progress.count,
            "percent":percent,"bytes":progress.bytes}),
        )
    }

    fn finish(&mut self) -> Result<Value> {
        let job = self.job.take().context("No active operation.")?;
        let output = job
            .worker
            .join()
            .map_err(|_| anyhow::anyhow!("Archive worker stopped."))??;
        Ok(match output {
            ResultKind::Scanned(plan) => {
                self.revision += 1;
                let reply = json!({"running":false,"revision":self.revision,"files":plan.files,
                    "folders":plan.entries.len()-plan.files,"bytes":plan.bytes});
                self.plan = Some(Arc::new(plan));
                reply
            }
            ResultKind::Saved(report) => json!({"running":false,"path":report.path,
                "input":report.input,"output":report.output,"seconds":report.elapsed.as_secs_f64()}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rejected_selection_keeps_last_manifest_but_revokes_write_approval() -> Result<()> {
        let fixture = tempfile::tempdir_in(std::env::current_dir()?)?;
        let parent = fixture.path();
        let folder = parent.join("Folder");
        fs::create_dir(&folder)?;
        fs::write(folder.join("a.txt"), "hi")?;
        fs::write(folder.join("b.txt"), "longer")?;
        let mut engine = Engine::default();
        engine.handle(&json!({"op":"scan","roots":[folder],"flat":false}))?;
        let revision = engine.finish()?["revision"].clone();
        let plan = engine.handle(&json!({"op":"review","revision":revision,"name":"archive",
            "directory":parent,"tar":false,"level":9}))?;
        engine
            .handle(&json!({"op":"scan","roots":[folder,parent.join("missing")],"flat":false}))?;
        assert!(engine.finish().is_err());
        assert!(
            engine
                .handle(&json!({"op":"create","token":plan["token"]}))
                .is_err()
        );
        let page = engine.handle(&json!({"op":"browse","revision":revision,"query":"folder","offset":0,"files":true,"order":"largest"}))?;
        assert_eq!(page["matches"], 2);
        assert_eq!(page["bytes"], 8);
        assert_eq!(page["rows"][0]["name"], "Folder/b.txt");
        assert!(!parent.join("archive.zip").exists());
        Ok(())
    }

    #[test]
    fn browses_flattened_manifest_then_creates_only_the_reviewed_target() -> Result<()> {
        let fixture = tempfile::tempdir_in(std::env::current_dir()?)?;
        let root = fixture.path();
        let folder = root.join("My files");
        fs::create_dir(&folder)?;
        fs::write(folder.join("Notes.txt"), vec![b'x'; 5000])?;
        let mut engine = Engine::default();
        engine.handle(&json!({"op":"scan","flat":true,"roots":[folder]}))?;
        let revision = engine.finish()?["revision"].clone();
        let page = engine
            .handle(&json!({"op":"browse","revision":revision,"query":"NOTES","offset":0}))?;
        assert_eq!(page["rows"][0]["name"], "Notes.txt");
        assert!(engine.handle(&json!({"op":"create","token":0})).is_err());
        let review = engine.handle(&json!({"op":"review","revision":revision,"name":"Notes","directory":root,"tar":true,"level":6}))?;
        let path = root.join("Notes.tar.gz");
        assert!(!path.exists());
        engine.handle(&json!({"op":"create","token":review["token"]}))?;
        let report = engine.finish()?;
        assert_eq!(report["output"], fs::metadata(&path)?.len());
        assert_eq!(report["input"], 5000);
        assert!(
            engine
                .handle(&json!({"op":"create","token":review["token"]}))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn refresh_invalidates_approval_and_changed_sources_abort_creation() -> Result<()> {
        let fixture = tempfile::tempdir_in(std::env::current_dir()?)?;
        let root = fixture.path();
        let file = root.join("note.txt");
        fs::write(&file, "before")?;
        let scan = json!({"op":"scan","flat":false,"roots":[file]});
        let review = |revision: &Value| json!({"op":"review","revision":revision,"name":"new","directory":root,"tar":false,"level":1});
        let mut engine = Engine::default();
        engine.handle(&scan)?;
        let first = engine.finish()?;
        let old = engine.handle(&review(&first["revision"]))?;
        engine.handle(&scan)?;
        let second = engine.finish()?;
        assert!(
            engine
                .handle(&json!({"op":"create","token":old["token"]}))
                .is_err()
        );
        assert!(engine.handle(&review(&first["revision"])).is_err());
        let approved = engine.handle(&review(&second["revision"]))?;
        fs::write(file, "after the scan")?;
        engine.handle(&json!({"op":"create","token":approved["token"]}))?;
        assert!(engine.finish().is_err());
        assert!(!root.join("new.zip").exists());
        Ok(())
    }
}
